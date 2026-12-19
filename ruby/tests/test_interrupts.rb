# frozen_string_literal: true

# Every way in which Ruby stops a thread must stop native work promptly, raise
# its own exception, run `ensure` and leave neither threads nor files behind.

require_relative "helper"
require "timeout"

class InterruptsTest < GagarchiveTest
  # Verification takes about a second per GiB. A single read returns all of the
  # compressed bytes, so only checks while decoding can stop it.
  SIZE = 3 << 30
  ARCHIVE = begin
    output = StringIO.new("".b)
    Gagarchive::Writer.open(output) { |writer| writer.add_file("zeros", Zeros.new(SIZE)) }
    output.string
  end
  MANY = begin
    output = StringIO.new("".b)
    Gagarchive::Writer.open(output) { |w| 5000.times { |i| w.add_file(format("%05d", i), "") } }
    output.string
  end
  # Longer than this means that an operation ran to its end.
  PROMPT = 0.5

  # Threads of this process as the system sees them.
  def self.native_threads
    return Dir.children("/proc/self/task").size if File.directory?("/proc/self/task")

    `ps -M #{Process.pid}`.lines.size - 1
  end

  # Ruby keeps a few threads of its own around. Leaks of ours would add up.
  def self.allowed_threads
    @allowed_threads ||= native_threads + 6
  end

  def setup
    super
    self.class.allowed_threads
    @archive = path("zeros.gga")
    File.binwrite(@archive, ARCHIVE)
    Dir.mkdir(path("big"))
    # Sparse files take time to read but no space.
    4.times { |i| File.open(path("big", i.to_s), "wb") { |file| file.truncate(1 << 30) } }
    @files = files
  end

  def assert_no_threads_left
    allowed = self.class.allowed_threads
    limit = clock + 5
    sleep 0.01 while self.class.native_threads > allowed && clock < limit
    assert_operator self.class.native_threads, :<=, allowed
  end

  OPERATIONS = {
    verify: ->(t) { Gagarchive.open(t.path("zeros.gga"), &:verify) },
    read: ->(t) { Gagarchive.open(t.path("zeros.gga")) { |reader| reader.read("zeros") } },
    io: ->(t) { Gagarchive.open(StringIO.new(ARCHIVE)) { |r| r.read_to("zeros", Discard.new) } },
    stream: lambda do |t|
      Gagarchive.open(t.path("zeros.gga")) { |r| r.open("zeros") { |s| nil while s.read(1 << 20) } }
    end,
    list: ->(_) { Gagarchive.open(StringIO.new(MANY)) { |r| loop { r.entries.each(&:path) } } },
    write: lambda do |t|
      Gagarchive::Writer.open(t.path("new.gga")) { |w| w.add_file("a", Zeros.new, codec: :store) }
    end,
    write_io: lambda do |_|
      Gagarchive::Writer.open(Discard.new) { |w| w.add_file("a", Zeros.new, codec: :store) }
    end,
    app_verify: ->(t) { Gagarchive::App.verify(t.path("zeros.gga")) },
    app_extract: ->(t) { Gagarchive::App.extract(t.path("zeros.gga"), t.path("out")) },
    app_pack: ->(t) { Gagarchive::App.pack(t.path("big"), t.path("new.gga"), compression: :zstd) },
    app_progress: ->(t) { Gagarchive::App.pack(t.path("big"), t.path("new.gga")) { |_| nil } }
  }.freeze

  WAYS = {
    signal: lambda do |work|
      sent = nil
      main = Thread.current
      Thread.new do
        sleep 0.1
        sent = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        Process.kill(:INT, Process.pid)
      end
      begin
        raise "signals reach only the main thread" unless main == Thread.main

        work.call
      rescue Interrupt
        sent
      end
    end,
    kill: lambda do |work|
      cleaned = false
      thread = Thread.new do
        work.call
      ensure
        cleaned = true
      end
      sleep 0.1
      sent = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      thread.kill.join(10)
      sent if cleaned && !thread.alive? && thread.value.nil?
    end,
    raise: lambda do |work|
      failure = RuntimeError.new("from another thread")
      thread = Thread.new do
        Thread.current.report_on_exception = false
        work.call
      end
      sleep 0.1
      sent = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      thread.raise(failure)
      begin
        thread.join(10)
      rescue RuntimeError => error
        sent if error.equal?(failure)
      end
    end,
    timeout: lambda do |work|
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      begin
        Timeout.timeout(0.1) { work.call }
      rescue Timeout::Error
        started + 0.1
      end
    end
  }.freeze

  OPERATIONS.each do |operation, work|
    WAYS.each do |way, stop|
      define_method(:"test_#{way}_stops_#{operation}") do
        sent = stop.call(-> { work.call(self) })
        elapsed = clock - sent if sent
        assert sent, "the operation was not stopped by its own exception"
        assert_operator elapsed, :<, PROMPT
        # The operation has cleaned up before it raises. Extraction keeps the
        # directory that it created.
        FileUtils.rm_rf(path("out")) if operation == :app_extract
        assert_equal @files, files
        assert_no_threads_left
      end
    end
  end

  def test_the_operations_would_take_much_longer
    started = clock
    assert Gagarchive.open(@archive, &:verify)
    assert_operator clock - started, :>, 2 * PROMPT
  end

  def test_handled_signals_do_not_stop_an_operation
    count = 0
    previous = trap("USR1") { count += 1 }
    sender = Thread.new { loop { sleep(0.005) && Process.kill(:USR1, Process.pid) } }
    assert Gagarchive.open(@archive, &:verify)
    assert_equal 1, Gagarchive::App.verify(@archive).info.entry_count
    assert_operator count, :>, 20
  ensure
    sender.kill.join
    trap("USR1", previous)
  end

  def test_handle_interrupt_decides_when_exceptions_arrive
    { never: false, on_blocking: true }.each do |timing, prompt|
      verified = false
      thread = Thread.new do
        Thread.current.report_on_exception = false
        Thread.handle_interrupt(RuntimeError => timing) do
          verified = Gagarchive.open(@archive, &:verify)
        end
      end
      sleep 0.1
      thread.raise("later")
      assert_raises(RuntimeError) { thread.join }
      assert_equal !prompt, verified
    end
  end

  # Interrupt a thread again and again, but only while it runs the block that
  # it gets. Return how often that happened.
  def hammer(limit)
    tick = Class.new(Exception)
    interrupted = 0
    failure = nil
    ready = Queue.new
    thread = Thread.new do
      attempt = lambda do |&work|
        Thread.handle_interrupt(tick => :immediate, &work)
      rescue tick
        interrupted += 1
        nil
      end
      Thread.handle_interrupt(tick => :never) do
        ready << true
        yield attempt while interrupted < limit
      rescue StandardError => failure
        # Raised below, because the next interrupt would replace it here.
      end
    end
    thread.report_on_exception = false
    ready.pop
    while thread.alive? && interrupted < limit
      thread.raise(tick)
      sleep 0.0001
    end
    begin
      thread.join
    rescue tick
      # The last one arrived after the end.
      nil
    end
    raise failure if failure

    assert_operator interrupted, :>=, limit
  end

  def test_an_interrupted_stream_continues_where_it_was
    content = Random.new(1).bytes(2_000_000)
    archive = archive({ "random" => content })
    File.binwrite(path("small.gga"), archive)
    [-> { StringIO.new(archive) }, -> { path("small.gga") }].each do |source|
      hammer(300) do |attempt|
        Gagarchive.open(source.call) do |opened|
          stream = opened.open("random")
          ended = false
          until ended
            attempt.call do
              position = stream.pos
              block = stream.read(1 + (position % 30_011))
              raise "wrong data" unless block == content.byteslice(position, block.bytesize)

              ended = stream.pos == content.bytesize && stream.eof?
            end
          end
        end
      end
    end
  end

  # A call that was interrupted anywhere must not keep the writer to itself.
  def test_an_interrupted_writer_stays_available
    hammer(500) do |attempt|
      writer = Gagarchive::Writer.open(Discard.new)
      1000.times do |i|
        data = i % 10 == 9 ? "x" * 300_000 : "abc"
        next if attempt.call { writer.add_file(format("%05d", i), data, codec: :store) }

        # The interrupt came between two steps, or it ended the archive.
        begin
          writer.checkpoint
        rescue IOError, Gagarchive::Error
          break
        end
      end
      writer.close
    end
  end

  # Interrupt one thread and let another one close its writer.
  def test_closing_an_interrupted_writer_removes_its_files
    data = Random.new(1).bytes(1 << 18)
    100.times do |i|
      writer = Gagarchive::Writer.open(path("new.gga"), zstd_level: 19)
      input = Object.new
      input.define_singleton_method(:read) { |length| data.byteslice(0, length) }
      thread = Thread.new { writer.add_file("a", input) }
      thread.report_on_exception = false
      sleep 0.002 + ((i % 10) * 0.0005)
      thread.raise(IOError, "stop")
      # The thread may not have noticed yet.
      writer.close
      assert_predicate writer, :closed?
      assert_equal @files, files
      assert_equal "stop", raised(IOError) { thread.join }.message
    end
  end

  def test_leaving_the_block_of_a_writer_stops_other_threads
    failure = RuntimeError.new("give up")
    [true, false].product([true, false]).each do |kill, large|
      20.times do |i|
        thread = nil
        error = raised do
          Gagarchive::Writer.open(path("new.gga")) do |writer|
            thread = Thread.new do
              Thread.current.report_on_exception = false
              next writer.add_file("a", Zeros.new) if large

              10_000_000.times { |n| writer.add_file(format("%08d", n), "x" * 10_000) }
            end
            sleep 0.001 * (i % 7)
            thread.kill if kill
            raise failure
          end
        end
        assert_same failure, error
        assert_equal @files, files
        next assert_nil(thread.value) if kill

        assert_includes [IOError, Gagarchive::CancelledError], raised { thread.join }.class
      end
    end
    assert_no_threads_left
  end

  # Serves an archive over HTTP until it is told to stall.
  def stalling_server(data)
    stalled = Queue.new
    server = TCPServer.new("127.0.0.1", 0)
    state = { stall: false, url: "http://127.0.0.1:#{server.addr[1]}/a.gga", stalled: }
    clients = []
    thread = Thread.new do
      loop do
        clients << (socket = server.accept)
        range = nil
        while (line = socket.gets.to_s.strip) && !line.empty?
          range = line[/\Arange: bytes=(.*)\z/i, 1] || range
        end
        next stalled << true if state[:stall]

        first, last = range.split("-", 2)
        first, last = first.empty? ? [data.bytesize - last.to_i, data.bytesize - 1] : [first.to_i, last.to_i]
        socket.write("HTTP/1.1 206 Partial Content\r\nETag: \"1\"\r\nConnection: close\r\n" \
                     "Content-Range: bytes #{first}-#{last}/#{data.bytesize}\r\n" \
                     "Content-Length: #{last - first + 1}\r\n\r\n", data[first..last])
        socket.close
      end
    end
    @servers << Object.new.tap do |stopper|
      stopper.define_singleton_method(:stop) do
        thread.kill.join
        [server, *clients].each(&:close)
      end
    end
    state
  end

  # Leave a call that waits for a server and return how long that took.
  def leave_request(server)
    failure = RuntimeError.new("stop")
    thread = Thread.new { yield }
    thread.report_on_exception = false
    assert server[:stalled].pop(timeout: 10), "no request"
    started = clock
    thread.raise(failure)
    assert_same failure, raised { thread.join }
    clock - started
  end

  def test_reading_over_http_does_not_wait_for_the_server
    skip "built without HTTP support" unless NATIVE::HTTP

    app = Gagarchive::App
    server = stalling_server(MANY)
    source = nil
    open = -> { app::Source.http(server[:url], timeout: 3, retries: 0) }
    assert_equal 5000, app.verify(open.call).info.entry_count
    [->(_) { open.call }, ->(source) { app.verify(source) },
     ->(source) { app.list_entries(source).to_a }].each do |use|
      server[:stall] = false
      source = open.call
      server[:stall] = true
      assert_operator leave_request(server) { use.call(source) }, :<, PROMPT
    end
    # A token works as fast as an interrupt.
    token = app::CancellationToken.new
    thread = Thread.new { app.verify(source, cancel: token) }
    thread.report_on_exception = false
    assert server[:stalled].pop(timeout: 10), "no request"
    started = clock
    token.cancel
    assert_raises(Gagarchive::CancelledError) { thread.join }
    assert_operator clock - started, :<, PROMPT
    # The threads end when their requests do.
    assert_no_threads_left
  end

  def test_writing_over_http_cleans_up_before_it_raises
    skip "built without HTTP support" unless NATIVE::HTTP

    app = Gagarchive::App
    server = stalling_server(MANY)
    source = app::Source.http(server[:url], timeout: 1, retries: 0)
    server[:stall] = true
    elapsed = leave_request(server) { app.build_index(source, path("new.ggi")) }
    assert_includes 0.5..2.0, elapsed
    assert_equal @files, files
  end

  def test_a_second_interrupt_does_not_skip_the_cleanup
    20.times do |i|
      thread = Thread.new { Gagarchive::App.pack(path("big"), path("new.gga"), compression: :zstd) }
      thread.report_on_exception = false
      sleep 0.03
      5.times do
        thread.raise(IOError, "again") if thread.alive?
        sleep i * 0.0002
      end
      assert_raises(IOError) { thread.join }
      assert_equal @files, files
    end
  end

  def leave(way)
    catch(:out) do
      yield ->(*) { throw :out } if way == :throw
      yield ->(*) { raise StopIteration } if way == :raise
    rescue StopIteration
      nil
    end
  end

  def test_leaving_a_block_stops_the_operation
    app = Gagarchive::App
    destination = path("new.gga")
    assert_equal 1, (app.pack(path("big"), destination) { |_| break 1 })
    assert_equal 2, (Gagarchive::Writer.open(destination) { |_| break 2 })
    assert_equal 3, (app.list_entries(@archive) { |_| break 3 })
    Gagarchive.open(@archive) do |reader|
      assert_equal 4, (reader.entries { |_| break 4 })
      assert_equal 5, (reader.each_chunk("zeros") { |_| break 5 })
      assert_equal 6, (reader.open("zeros") { |_| break 6 })
    end
    %i[throw raise].each do |way|
      leave(way) { |stop| app.pack(path("big"), destination, &stop) }
      leave(way) { |stop| Gagarchive::Writer.open(destination, &stop) }
      leave(way) { |stop| app.list_entries(@archive, &stop) }
    end
    assert_equal @files, files
    assert_no_threads_left
  end

  def test_abandoned_enumerators_end_their_threads
    File.binwrite(path("many.gga"), MANY)
    start = lambda do
      Array.new(20) { Gagarchive::App.list_entries(path("many.gga"), batch_size: 1).tap(&:next) }.size
    end
    # Ruby keeps whatever an old value on the stack seems to refer to. The stack
    # of a thread that has ended is gone.
    assert_equal 20, Thread.new(&start).value
    5.times { GC.start }
    allowed = self.class.allowed_threads
    sleep 0.05 until self.class.native_threads <= allowed || (tries = (tries || 0) + 1) > 60
    assert_operator self.class.native_threads, :<=, allowed
  end
end
