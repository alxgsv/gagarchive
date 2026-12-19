# frozen_string_literal: true

# Servers such as Puma and Unicorn fork after loading the application. What a
# child can use is either independent of the parent or refuses to work. It never
# hangs and never touches the files of the parent.

require_relative "helper"

class ForkTest < GagarchiveTest
  PRELUDE = <<~'RUBY'
    require "gagarchive"
    require "stringio"
    require "timeout"
    include Gagarchive

    # Run the block in a child and fail if it hangs or raises.
    def child
      pid = fork do
        yield
        exit!(0)
      rescue Exception => error
        warn error.full_message(highlight: false)
        exit!(1)
      end
      finish(pid)
    end

    def finish(pid)
      Timeout.timeout(30) { Process.wait(pid) }
      raise "child failed" unless $?.success?
    rescue Timeout::Error
      Process.kill(:KILL, pid)
      raise
    end

    def refused(handle = nil)
      yield
      raise "#{handle} was not refused"
    rescue UnsupportedError => error
      raise error unless error.message.include?("before fork")
    end
  RUBY

  def script(code, *arguments, **options)
    skip "no fork on this platform" unless Process.respond_to?(:fork)
    ruby(PRELUDE + code, *arguments, **options)
  end

  def test_readers_and_new_operations_work_in_a_child
    Gagarchive::App.pack(tree, path("a.gga"), index: true)
    script(<<~'RUBY', path("a.gga"), @dir)
      archive, dir = ARGV
      reader = Gagarchive.open(archive)
      memory = Gagarchive.open(Bytes.new(File.binread(archive)))
      stream = reader.open("2024/birthday.jpg")
      stream.read(10)
      listing = reader.entries(batch_size: 1)
      listing.next
      # Leave native threads behind, also one that is waiting.
      App.verify(archive)
      waiting = App.list_entries(archive, batch_size: 1)
      waiting.next
      jobs = App::PackJobs.new(File.join(dir, "jobs"))
      job = jobs.create(File.join(dir, "photos"), File.join(dir, "job.gga"))
      2.times do |i|
        child do
          [reader, memory].each do |opened|
            opened.verify
            opened.verify_index
            raise "read" unless opened.read("2024-") == "abc"
          end
          raise "stream" unless stream.read.bytesize == 149_990
          raise "listing" unless listing.next.path == "2024-"
          raise "entries" unless App.list_entries(archive).count == 6
          App.extract(archive, File.join(dir, "out#{i}")) { |_| nil }
          Writer.open(File.join(dir, "new#{i}.gga")) { |writer| writer.add_file("a", "abc") }
          raise "status" unless job.status.total_entries == 6
        end
      end
      child { job.resume }
      raise "resumed" unless job.status.phase == :completed
      raise "parent" unless stream.read.bytesize == 149_990 && waiting.next.path == "2024-"
    RUBY
    assert_equal %w[a.gga a.ggi job.gga jobs new0.gga new1.gga out0 out1 photos], files
    assert_equal snapshot(path("photos")), snapshot(path("out1"))
  end

  def test_writers_belong_to_their_process
    script(<<~'RUBY', path("a.gga"), path("a.ggi"))
      writer = Writer.open(ARGV[0], index: ARGV[1])
      writer.add_file("a", "x" * 100_000, codec: :store)
      child do
        refused { writer.add_file("b", "from the child") }
        refused { writer.checkpoint }
        refused { writer.finish }
        writer.close
        writer = nil
        3.times { GC.start }
      end
      # An ordinary exit also collects everything.
      fork { exit }
      Process.wait
      writer.add_file("b", "from the parent")
      raise "entries" unless writer.finish.entry_count == 2
      Gagarchive.open(ARGV[0], index: ARGV[1]) do |reader|
        reader.verify
        raise "content" unless reader.read("b") == "from the parent"
      end
    RUBY
    assert_equal %w[a.gga a.ggi], files
  end

  def test_operations_in_progress_stay_with_the_parent
    Dir.mkdir(path("big"))
    2.times { |i| File.open(path("big", i.to_s), "wb") { |file| file.truncate(1 << 29) } }
    script(<<~'RUBY', path("big"), path("big.gga"))
      children = 0
      App.pack(ARGV[0], ARGV[1]) do |progress|
        next if children == 2 || progress.completed_entries == 2

        children += 1
        # The child leaves the block by an exception and must not wait for a
        # thread that exists only in the parent.
        pid = fork { raise SystemExit }
        Process.wait(pid)
        raise "child failed" unless $?.success?
      end
      raise "too fast" unless children == 2
      App.verify(ARGV[1])
    RUBY
    assert_equal %w[big big.gga], files
  end

  def test_listings_in_progress_are_refused
    Gagarchive::Writer.open(path("a.gga")) do |writer|
      100.times { |i| writer.add_file(format("%02d", i), "") }
    end
    script(<<~'RUBY', path("a.gga"))
      count = 0
      parent = Process.pid
      begin
        App.list_entries(ARGV[0], batch_size: 1) do |_|
          next unless (count += 1) == 3
          # Both processes continue with the loop.
          pid = fork
          finish(pid) if pid
        end
      rescue UnsupportedError => error
        raise if Process.pid == parent

        exit!(count == 3 && error.message.include?("before fork"))
      end
      exit!(1) unless Process.pid == parent
      raise "count" unless count == 100

      entries = App.list_entries(ARGV[0], batch_size: 1)
      entries.next
      child { refused { 10.times { entries.next } } }
      raise "parent" unless entries.next.path == "01"
    RUBY
  end

  def test_remote_sources_belong_to_their_process
    skip "built without HTTP support" unless NATIVE::HTTP

    Gagarchive::App.pack(tree, path("a.gga"))
    server = serve("serve-http", path("a.gga"))
    script(<<~'RUBY', server.url)
      source = App::Source.http(ARGV[0])
      App.verify(source)
      child do
        refused { App.verify(source) }
        refused { App.list_entries(source).to_a }
        App.verify(App::Source.http(ARGV[0]))
      end
      App.verify(source)
    RUBY
  end

  def test_s3_clients_belong_to_their_process
    skip "built without S3 support" unless NATIVE::S3

    server = serve("serve-restore")
    # Without this macOS stops children that read the system certificates.
    env = server.environment.merge("OBJC_DISABLE_INITIALIZE_FORK_SAFETY" => "YES")
    script(<<~'RUBY', @dir, env:)
      require "gagarchive/s3"
      # Loading the library before a fork is fine.
      child { S3::Client.new(region: "eu-west-1").head("s3://photos/online.gga") }
      jobs = S3::UploadJobs.new(File.join(ARGV[0], "jobs"))
      child { raise "jobs" unless jobs.list.empty? }

      client = S3::Client.new(region: "eu-west-1")
      source = client.open("s3://photos/online.gga")
      child do
        refused { client.head("s3://photos/online.gga") }
        refused { client.list_objects("s3://photos/photos/").first }
        refused { S3::Client.new(region: "eu-west-1") }
        refused { App.verify(source) }
      end
      client.head("s3://photos/online.gga")
    RUBY
  end

  def test_macos_restrictions_are_explained
    skip "needs S3 support on macOS" unless NATIVE::S3 && RbConfig::CONFIG["host_os"].include?("darwin")

    server = serve("serve-restore")
    script(<<~'RUBY', env: server.environment)
      require "gagarchive/s3"
      child do
        S3::Client.new(region: "eu-west-1")
        raise "not refused"
      rescue UnsupportedError => error
        raise error unless error.message.include?("OBJC_DISABLE_INITIALIZE_FORK_SAFETY=YES")
      end
    RUBY
  end

  def test_transfers_belong_to_their_process
    skip "built without S3 support" unless NATIVE::S3

    server = serve("serve-upload")
    script(<<~'RUBY', tree, @dir, env: server.environment)
      require "gagarchive/s3"
      client = S3::Client.new(region: "eu-west-1")
      transfer = client.pack(ARGV[0], "s3://photos/a.gga", work_dir: ARGV[1])
      child do
        2.times { refused { transfer.execute } }
        refused { transfer.plan }
        raise "open" unless transfer.closed?
        transfer.close
        refused { transfer.plan }
      end
      raise "scratch" unless File.directory?(transfer.plan.job_dir)
      raise "entries" unless transfer.execute.archive.entries == 6
    RUBY
  end
end
