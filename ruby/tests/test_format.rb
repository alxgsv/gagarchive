# frozen_string_literal: true

# The Format API against the shared vectors and the Rust implementation.

require_relative "helper"
require "pathname"
require "timeout"
require "zlib"

class FormatTest < GagarchiveTest
  VALID = MANIFEST["valid"].keys.sort
  INTEGRITY = %w[uuid content page root footer checksum].freeze
  SOURCES = {
    path: ->(name) { File.join(VECTORS, name) },
    pathname: ->(name) { Pathname(VECTORS) / name },
    bytes: ->(name) { Gagarchive::Bytes.new(File.binread(File.join(VECTORS, name))) },
    file: ->(name) { File.open(File.join(VECTORS, name)) },
    string_io: ->(name) { StringIO.new(File.binread(File.join(VECTORS, name))) },
    short: ->(name) { ShortReads.new(File.binread(File.join(VECTORS, name))) }
  }.freeze

  def expected(item)
    time = Integer(item["mtime_ns"])
    { path: [item["path_hex"]].pack("H*").force_encoding("UTF-8"),
      kind: item["kind"].zero? ? :file : :directory,
      codec: item["codec"].zero? ? :store : :zstd,
      mode: (item["mode"] unless item["mode"] == 0xFFFF),
      mtime_ns: (time unless time == -(2**63)),
      data_offset: item["data_offset"],
      stored_size: item["stored_size"],
      original_size: item["original_size"],
      content_digest: [item["content_digest"]].pack("H*") }
  end

  def content(item)
    item["data_hex"] && [item["data_hex"]].pack("H*")
  end

  def check_reader(name, pairing, reader)
    vector = MANIFEST["valid"][name]
    assert_equal pairing, reader.pairing
    info = reader.info
    assert_equal vector["archive_id"].delete("-"), info.archive_id.delete("-")
    assert_equal vector.values_at("archive_size", "index_size"), [info.archive_size, info.index_size]
    assert_equal vector["entries"].size, info.entry_count
    assert reader.verify_index
    entries = reader.entries(batch_size: 2).to_a
    assert_equal(vector["entries"].map { |item| expected(item) }, entries.map(&:to_h))
    entries.zip(vector["entries"]) { |entry, item| check_entry(reader, entry, content(item)) }
    vector.fetch("subtrees", {}).each do |directory, paths|
      assert_equal paths, reader.entries(directory).map(&:path)
    end
    vector.fetch("absent", []).each do |path|
      assert_equal :not_found, raised(Gagarchive::NotFoundError) { reader.lookup(path) }.kind
    end
    return assert reader.verify unless pairing == :unchecked

    assert_raises(Gagarchive::UnavailableError) { reader.verify }
  end

  def check_entry(reader, entry, data)
    assert_equal Encoding::UTF_8, entry.path.encoding
    assert_equal entry, reader.lookup(entry.path)
    if reader.pairing == :unchecked || data.nil?
      unchecked = reader.pairing == :unchecked
      kind = unchecked ? Gagarchive::UnavailableError : Gagarchive::UnsupportedError
      assert_raises(kind) { reader.read(entry.path) }
      assert_raises(kind) { reader.open(entry.path) }
      return
    end
    assert_equal data, reader.read(entry.path)
    assert_equal Encoding::BINARY, reader.read(entry.path).encoding
    assert_equal data, reader.each_chunk(entry.path).to_a.join.b
    sink = StringIO.new("".b)
    assert_equal entry, reader.read_to(entry.path, sink)
    assert_equal data, sink.string
    assert_equal(data, reader.open(entry.path, &:read))
  end

  VALID.product(SOURCES.keys) do |name, source|
    define_method(:"test_valid_vector_#{name}_from_#{source}") do
      open = SOURCES[source]
      archive = open.call("#{name}.gga")
      index = open.call("#{name}.ggi")
      Gagarchive.open(archive) { |reader| check_reader(name, :embedded, reader) }
      Gagarchive.open(archive, index:) { |reader| check_reader(name, :matched, reader) }
      Gagarchive.open_index(index) { |reader| check_reader(name, :unchecked, reader) }
    end
  end

  MANIFEST["invalid"].keys.product(%i[path bytes short]) do |name, source|
    define_method(:"test_invalid_vector_#{name}_from_#{source}") do
      kind = INTEGRITY.include?(name) ? Gagarchive::IntegrityError : Gagarchive::MalformedError
      assert_raises(kind) { Gagarchive.open(SOURCES[source].call("invalid/#{name}.gga"), &:verify) }
    end
  end

  def test_the_manifest_is_exercised_completely
    assert_equal 1, MANIFEST["version"]
    assert_equal [9, 21], [VALID.size, MANIFEST["invalid"].size]
    assert_empty INTEGRITY - MANIFEST["invalid"].keys
    assert(MANIFEST["valid"].values.any? { |vector| vector.key?("subtrees") })
    assert(MANIFEST["valid"].values.any? { |vector| vector.key?("absent") })
  end

  def test_rejected_pairs_lookup_and_oversized_root
    MANIFEST["reject_pairs"].each do |archive, index|
      integrity = %w[invalid/uuid.gga invalid/footer.gga].include?(archive)
      kind = integrity ? Gagarchive::IntegrityError : Gagarchive::MalformedError
      assert_raises(kind) do
        Gagarchive.open(File.join(VECTORS, archive), index: File.join(VECTORS, index))
      end
    end
    reject = MANIFEST["reject_lookup"]
    Gagarchive.open(File.join(VECTORS, reject["archive"])) do |reader|
      assert_raises(Gagarchive::MalformedError) { reader.lookup(reject["path"]) }
    end
  end

  # A virtual object far larger than memory, with only a footer.
  class Virtual
    attr_reader :requests, :pos

    def initialize(size, footer)
      @size = size
      @footer = footer
      @requests = []
    end

    def seek(offset, whence = IO::SEEK_SET)
      @pos = whence == IO::SEEK_END ? @size + offset : offset
      0
    end

    def read(length)
      @requests << [@pos, length]
      @footer
    end
  end

  def test_the_size_of_an_index_costs_no_memory
    oversized = MANIFEST["oversized_root"]
    size = Integer(oversized["index_size"])
    source = Virtual.new(size, [oversized["footer_hex"]].pack("H*"))
    assert_raises(Gagarchive::MalformedError) { Gagarchive.open_index(source) }
    assert_equal (2**61) + 136, size
    assert_equal [[size - 64, 64]], source.requests
  end

  def test_digest_failures_reach_every_kind_of_consumer
    %w[content checksum].each do |name|
      reader = Gagarchive.open(ShortReads.new(vector("invalid/#{name}.gga")))
      entry = reader.entries.find(&:file?)
      assert_raises(Gagarchive::IntegrityError) { reader.read(entry.path) }
      assert_raises(Gagarchive::IntegrityError) { reader.read_to(entry.path, StringIO.new) }
      assert_raises(Gagarchive::IntegrityError) { reader.each_chunk(entry.path) { |_| flunk } }
      stream = reader.open(entry.path)
      2.times do
        assert_raises(Gagarchive::IntegrityError) { stream.read(entry.original_size) }
        assert_raises(Gagarchive::IntegrityError) { stream.read }
        assert_raises(Gagarchive::IntegrityError) { stream.eof? }
      end
    end
  end

  def large_archive(corrupt: false)
    content = Array.new(99_999) { |i| Digest::SHA256.digest([i].pack("N")) }.join
    entry = nil
    data = archive { |w| entry = w.add_file("large", StringIO.new(content), codec: :store) }
    if corrupt
      last = entry.data_offset + entry.stored_size - 1
      data.setbyte(last, data.getbyte(last) ^ 1)
    end
    [data, content]
  end

  def test_streams_withhold_the_last_block_until_the_digest_matches
    [method(:memory), StringIO.method(:new)].each do |source|
      data, content = large_archive
      Gagarchive.open(source.call(data)).open("large") do |stream|
        received = "".b
        while (block = stream.read(70_001))
          received << block
        end
        assert_equal content, received
      end

      data, content = large_archive(corrupt: true)
      reader = Gagarchive.open(source.call(data))
      stream = reader.open("large")
      received = "".b
      assert_raises(Gagarchive::IntegrityError) { loop { received << stream.readpartial(1 << 16) } }
      # The caller never holds a complete but unverified file.
      assert_includes 1...content.bytesize, received.bytesize
      assert content.start_with?(received)
      # A caller that carries on cannot mistake the failure for the end.
      2.times { assert_raises(Gagarchive::IntegrityError) { stream.read(1) } }
      sizes = []
      assert_raises(Gagarchive::IntegrityError) do
        reader.each_chunk("large") { |chunk| sizes << chunk.bytesize }
      end
      assert_includes 1...content.bytesize, sizes.sum
    end
  end

  # An input and output that fails on demand.
  class Broken < StringIO
    attr_accessor :failure, :ended, :once

    def read(length = nil, buffer = nil)
      if failure
        error = failure
        self.failure = nil if once
        raise error
      end
      ended ? nil : super
    end

    def write(_data)
      raise failure
    end
  end

  def test_short_sources_and_callers_exceptions
    source = Broken.new(vector("single.gga"))
    reader = Gagarchive.open(source)
    source.ended = true
    assert_equal :unavailable, raised(Gagarchive::UnavailableError) { reader.read("a") }.kind
    assert_raises(Gagarchive::UnavailableError) { reader.entries.next }
    assert_raises(Gagarchive::UnavailableError) { reader.verify_index }
    source.ended = false

    failure = Errno::ECONNRESET.new("from the caller")
    sink = Broken.new
    sink.failure = failure
    assert_same failure, raised { reader.read_to("a", sink) }
    source.failure = failure
    [-> { reader.read("a") }, -> { reader.entries.to_a }, -> { reader.verify },
     -> { reader.verify_index }, -> { reader.open("a") }].each do |use|
      assert_same failure, raised(&use)
    end
    # The exception is not attached to a later, unrelated failure.
    source.failure = nil
    assert_nil raised(Gagarchive::NotFoundError) { reader.lookup("missing") }.cause

    expected = reader.read("a")
    stream = reader.open("a")
    source.failure = failure
    source.once = true
    assert_same failure, raised { stream.read }
    assert_equal expected, stream.read
  end

  def test_unsuitable_objects_fail_closed
    [Object.new, 5, nil, []].each do |value|
      assert_raises(TypeError) { Gagarchive.open(value) }
      assert_raises(TypeError) { Gagarchive::Writer.open(value) }
      Gagarchive::Writer.open(StringIO.new) do |writer|
        assert_raises(TypeError) { writer.add_file("a", value) }
      end
    end
    assert_raises(TypeError) { Gagarchive.open_index(nil) }
    # A Pathname opens the file anew for each read, so it is no input.
    Gagarchive::Writer.open(StringIO.new) do |writer|
      assert_raises(TypeError) { writer.add_file("a", Pathname(__FILE__)) }
    end

    too_much = Class.new(StringIO) { def read(length, *) = super(length + 1) }
    assert_raises(IOError) { Gagarchive.open(too_much.new(vector("single.gga"))) }
    [nil, 0, -1, 4, "3"].each do |count|
      uncounted = Class.new(StringIO) { define_method(:write) { |_| count } }
      error = raised(TypeError) do
        Gagarchive::Writer.open(uncounted.new) { |writer| writer.add_file("a", "abc") }
      end
      assert_match(/number of bytes/, error.message)
    end

    error = raised(Gagarchive::UnavailableError) { Gagarchive.open(path("missing.gga")) }
    assert_equal Errno::ENOENT::Errno, error.errno
    assert_instance_of Errno::ENOENT, error.cause
    refute_includes error.full_message(highlight: false).lines.first, @dir
    assert_equal error.errno, Marshal.load(Marshal.dump(error)).errno
    assert_raises(Gagarchive::UnsupportedError) { Gagarchive.open(@dir) }
  end

  def test_a_string_is_always_a_path
    assert_raises(ArgumentError) { Gagarchive.open(vector("single.gga")) }
    assert Gagarchive.open(memory(vector("single.gga")), &:verify)
    File.binwrite(path("фото.gga"), vector("single.gga"))
    ["UTF-8", "BINARY"].each do |encoding|
      assert Gagarchive.open(path("фото.gga").force_encoding(encoding), &:verify)
    end
  end

  def test_entries_deliver_earlier_batches_before_a_late_failure
    skip "the type checker uses up enumerators" if defined?(RBS::Test)

    data = vector("multipage.gga")
    paths = Gagarchive.open(memory(data)) { |reader| reader.entries.map(&:path) }
    # The last record of the last page ends just before the root.
    last = data.rindex("GAGROOT\0".b) - 1
    data.setbyte(last, data.getbyte(last) ^ 1)
    batches = Gagarchive.open(memory(data)).entry_batches(batch_size: 100)
    first = batches.next
    assert_equal paths.first(first.size), first.map(&:path)
    assert_operator first.size, :<, paths.size
    # The end of a failed listing does not look like a successful one. Like
    # any Enumerator this one starts anew after an exception.
    assert_raises(Gagarchive::IntegrityError) { batches.next }
    assert_equal first, batches.next
  end

  def test_enumerators
    reader = Gagarchive.open(StringIO.new(vector("multipage.gga")))
    paths = reader.entries.map(&:path)
    assert_equal paths.size, reader.info.entry_count
    entries = reader.entries(batch_size: 1)
    assert_kind_of Enumerator, entries
    assert_equal paths.first, entries.next.path
    assert_equal paths[1], entries.next.path
    assert_equal paths.first, entries.first.path
    entries.rewind
    assert_equal paths.first, entries.next.path
    assert_equal paths.first(3), entries.lazy.map(&:path).reject(&:empty?).first(3)
    assert_equal [2] * (paths.size / 2), reader.entry_batches(batch_size: 2).map(&:size).first(paths.size / 2)
    # Two enumerations of one reader do not disturb each other.
    assert_equal paths, reader.entries.zip(reader.entries).map { |a, b| a.path if a == b }
    assert_same(reader, reader.entries { |_| nil })
    assert_same reader, reader.each_chunk(reader.entries.find(&:file?).path, &:itself)
    # Unsuitable arguments are reported by the call itself.
    [0, -1].each { |size| assert_raises(ArgumentError) { reader.entries(batch_size: size) } }
    assert_raises(ArgumentError) { reader.entries("\xff") }
    assert_raises(TypeError) { reader.entries(5) }
    assert_raises(TypeError) { reader.each_chunk(nil) }
    assert_raises(Gagarchive::NotFoundError) { reader.each_chunk("missing").next }
  end

  def test_entries_are_values
    data = archive { |w| w.add_file("a", "abc", mode: 0o640, mtime_ns: 1_700_000_000_123_456_789) }
    first, second = Array.new(2) { Gagarchive.open(memory(data)).lookup("a") }
    assert_equal first, second
    assert_equal first.hash, second.hash
    assert first.eql?(second)
    assert_equal 1, { first => 1 }[second]
    refute_equal first, "a"
    assert_equal Time.at(1_700_000_000, 123_456_789, :nsec), first.mtime
    assert_equal 123_456_789, first.mtime.nsec
    assert_match(/\A#<Gagarchive::Entry path="a" kind=:file/, first.inspect)
    case first
    in { path: "a", mode: } then assert_equal 0o640, mode
    end
    assert_raises(TypeError) { Gagarchive::Entry.allocate }
    assert_raises(TypeError) { Gagarchive::Entry.new }

    old = archive { |w| w.add_file("a", "", mtime_ns: -1) }
    entry = Gagarchive.open(memory(old)).lookup("a")
    assert_equal [-1, 999_999_999], [entry.mtime.to_i, entry.mtime.nsec]
    assert_nil entry.mode
    assert_nil Gagarchive.open(memory(archive({ "a" => "" }))).lookup("a").mtime
  end

  def test_reader_ownership
    source = StringIO.new(vector("multipage.gga"))
    reader = Gagarchive.open(source)
    entries = reader.entries(batch_size: 1)
    first = entries.next
    large, = large_archive
    stream = Gagarchive.open(memory(large)) { |opened| opened.open("large") }
    reader.close
    reader.close
    assert_predicate reader, :closed?
    refute_predicate source, :closed?
    [-> { reader.lookup("a") }, -> { reader.info }, -> { reader.entries }, -> { reader.verify },
     -> { reader.pairing }, -> { reader.verify_index }, -> { reader.open("a") }].each do |use|
      assert_equal "reader is closed", raised(IOError, &use).message
    end
    # What has started keeps its own reference to the source.
    assert_operator first.path, :<, entries.next.path
    assert_equal 99_999 * 32, stream.read.bytesize

    stream.close
    stream.close
    assert_predicate stream, :closed?
    assert_raises(IOError) { stream.read }
    assert_raises(IOError) { stream.eof? }
    assert_equal :value, Gagarchive.open(source) { :value }
  end

  def test_streams_behave_like_io
    skip "the type checker uses up enumerators" if defined?(RBS::Test)

    text = "first\nsecond\r\n\n\n\nthird, which is longer\nno newline at the end"
    [text, "", "\n\n", "a" * 600_000 << "\n" << "b" * 300_000].each do |content|
      reader = Gagarchive.open(StringIO.new(archive({ "a" => content })))
      File.binwrite(path("a"), content)
      like = ->(&block) { [File.open(path("a"), "rb", &block), reader.open("a", &block)] }
      {
        lines: ->(io) { io.each_line.to_a },
        chomped: ->(io) { io.each_line(chomp: true).to_a },
        paragraphs: ->(io) { io.each_line("").to_a },
        limited: ->(io) { io.each_line(7).first(1000) },
        separated: ->(io) { io.each_line("co", chomp: true).to_a },
        everything: ->(io) { [io.gets(nil), io.gets(nil), io.eof?] },
        mixed: ->(io) { [io.gets, io.pos, io.read(3), io.getbyte, io.gets(3), io.read, io.read(1)] },
        ends: ->(io) { [io.read, io.read, io.read(5), io.read(0), io.getbyte, io.gets, io.eof?] },
        partial: ->(io) { io.eof? ? [] : [io.readpartial(1), io.pos, io.readpartial(0)] },
        # A negative limit is none, even together with a separator.
        unlimited: ->(io) { [io.gets(-1), io.gets("co", -5), io.each_line(nil, -1).to_a] },
        limited_paragraphs: ->(io) { Array.new(5) { io.gets("", 3) } }
      }.each do |name, use|
        expected, actual = like.call(&use)
        assert_equal expected, actual, name
      end
    end

    reader = Gagarchive.open(StringIO.new(archive({ "a" => text })))
    stream = reader.open("a")
    assert_equal [text.bytesize, 0, Encoding::BINARY], [stream.size, stream.pos, stream.external_encoding]
    buffer = +"old"
    assert_same buffer, stream.read(5, buffer)
    assert_equal "first", buffer
    stream.read
    assert_nil stream.read(5, buffer)
    assert_equal "", buffer
    assert_raises(EOFError) { stream.readpartial(1) }
    assert_match(/EntryStream "a"/, stream.inspect)
    assert_equal text.lines.map(&:b), reader.open("a").to_a

    # Strings are binary, whatever the buffer was before.
    stream = reader.open("a")
    [-> { stream.read(1, _1) }, -> { stream.readpartial(1, _1) }, -> { stream.readpartial(0, _1) },
     -> { stream.read(nil, _1) }, -> { stream.read(1, _1) }, -> { stream.read(nil, _1) }].each do |use|
      buffer = +"old"
      use.call(buffer)
      assert_equal Encoding::BINARY, buffer.encoding
    end

    # A closed stream fails like a closed file, also if nothing is wanted.
    closed = [File.open(path("a"), "rb"), reader.open("a")].each(&:close)
    [-> { _1.read }, -> { _1.read(0) }, -> { _1.read(-1) }, -> { _1.readpartial(0) },
     -> { _1.readpartial(-1) }, -> { _1.getbyte }, -> { _1.gets }, -> { _1.gets(0) }, -> { _1.gets(-1) },
     -> { _1.gets("", 0) }, -> { _1.each_line(0) { nil } }, -> { _1.eof? }].each do |use|
      expected, actual = closed.map { |io| raised { use.call(io) } }
      assert_equal [expected.class, expected.message], [actual.class, actual.message]
    end

    output = StringIO.new("".b)
    assert_equal text.bytesize, IO.copy_stream(reader.open("a"), output)
    assert_equal text.b, output.string
    zipped = archive({ "z" => Zlib.gzip(text * 10_000) })
    plain = Gagarchive.open(StringIO.new(zipped)).open("z") { |io| Zlib::GzipReader.new(io).read }
    assert_equal text.b * 10_000, plain.b
  end

  def test_threads_share_one_io_object
    contents = Array.new(300) { |i| [format("%04d", i), (i % 256).chr.b * (i * 37)] }.to_h
    reader = Gagarchive.open(StringIO.new(archive(contents)))
    threads = (1..6).map do |step|
      Thread.new do
        contents.each_slice(step) { |(path, data), *| assert_equal data, reader.read(path) }
        assert_equal contents.keys, reader.entries(batch_size: 3).map(&:path)
      end
    end
    Timeout.timeout(60) { threads.each(&:join) }
  end

  def test_handles_refuse_concurrent_use
    # A source cannot wait for itself.
    nested = Class.new(StringIO) do
      attr_accessor :reader

      def read(*)
        reader&.verify
        super
      end
    end
    source = nested.new(vector("single.gga"))
    source.reader = reader = Gagarchive.open(source)
    Timeout.timeout(10) { assert_raises(ThreadError) { reader.verify } }
    source.reader = nil
    assert reader.verify

    writer = Gagarchive::Writer.open(StringIO.new)
    input = Class.new do
      define_method(:read) do |length|
        writer.add_file("nested", "") if (@calls = @calls.to_i + 1) > 1
        "\0" * length
      end
    end
    error = raised(ThreadError) { writer.add_file("a", input.new) }
    assert_equal "writer is already in use", error.message
  end

  # Runs a block inside its first call of `write` or `read`.
  class Intrusive < StringIO
    attr_accessor :visit

    def write(data)
      intrude
      super
    end

    def read(*)
      intrude
      super
    end

    private

    def intrude
      visit, @visit = @visit, nil
      visit&.call
    end
  end

  def writer_calls(writer)
    [-> { writer.add_file("x", "") }, -> { writer.add_file("x", StringIO.new) },
     -> { writer.add_directory("x") }, -> { writer.checkpoint }, -> { writer.finish }]
  end

  def test_writers_stay_exclusive_while_they_use_io_objects
    contents = %w[a b c].to_h { |name| [name, Random.bytes(200_000)] }
    [->(work) { work.call }, ->(work) { Thread.new(&work).join }].each do |run|
      %i[output input].each do |place|
        output = Intrusive.new("".b)
        writer = Gagarchive::Writer.open(output)
        refused = 0
        visit = lambda do
          run.call(lambda do
            writer_calls(writer).each do |use|
              assert_equal "writer is already in use", raised(ThreadError, &use).message
              refused += 1
            end
          end)
        end
        contents.each do |name, data|
          input = Intrusive.new(data)
          (place == :output ? output : input).visit = visit if name == "b"
          writer.add_file(name, input, codec: :store)
        end
        writer.finish
        assert_equal 5, refused
        Gagarchive.open(output) do |reader|
          assert reader.verify
          assert_equal(contents, reader.entries.to_h { |entry| [entry.path, reader.read(entry.path)] })
        end
      end
    end
  end

  def test_closing_a_writer_during_a_call
    [->(work) { work.call }, ->(work) { Thread.new(&work).join }].each do |run|
      # A small file is complete before its output is written. A large one is
      # still being read then.
      { 200_000 => false, 600_000 => true }.each do |size, cancelled|
        output = Intrusive.new("".b)
        writer = Gagarchive::Writer.open(output)
        writer.add_file("a", "x" * 200_000, codec: :store)
        output.visit = lambda do
          run.call(-> { writer.close })
          assert_predicate writer, :closed?
        end
        add = -> { writer.add_file("b", "x" * size, codec: :store) }
        cancelled ? assert_raises(Gagarchive::CancelledError, &add) : add.call
        assert_nil output.visit
        assert_equal "writer is closed", raised(IOError) { writer.finish }.message
        assert_nil writer.info
      end
    end
  end

  def test_native_reads_release_the_vm_lock
    data = archive { |writer| writer.add_file("zeros", Zeros.new(1 << 30)) }
    thread = Thread.new { Gagarchive.open(memory(data), &:verify) }
    ticks = 0
    ticks += 1 while thread.alive? && sleep(0.001)
    assert thread.value
    # Ruby switches threads after 100 ms at the latest, but not native code.
    assert_operator ticks, :>, 50
  end

  def test_the_writer_reproduces_the_store_vectors
    VALID.each do |name|
      vector = MANIFEST["valid"][name]
      archive = StringIO.new("".b)
      index = StringIO.new("".b)
      writer = Gagarchive::Writer.open(archive, index:, archive_id: vector["archive_id"])
      page = 1
      vector["entries"].each do |item|
        assert_equal page, writer.checkpoint.page_count unless item["page"] == page
        page = item["page"]
        fields = expected(item)
        metadata = fields.slice(:mode, :mtime_ns)
        data = content(item)
        entry = if data
                  writer.add_file(fields[:path], data, codec: fields[:codec], **metadata)
                else
                  writer.add_directory(fields[:path], **metadata)
                end
        assert_equal fields[:content_digest], entry.content_digest
      end
      info = writer.finish
      assert_equal info, writer.info
      assert archive.string.end_with?(index.string)
      if vector["entries"].all? { |item| item["codec"].zero? }
        assert_equal vector("#{name}.gga"), archive.string
        assert_equal vector("#{name}.ggi"), index.string
      end
      Gagarchive.open(archive, index:) { |reader| assert_equal info, reader.info && reader.verify && reader.info }
    end
  end

  def test_ruby_archives_in_rust
    contents = { "empty" => "", "фото" => nil, "фото/large" => [*0..255].pack("C*") * 9000,
                 "фото/\u{feff}🪿" => "гусь" }
    archive = path("a.gga")
    index = path("a.ggi")
    info = Gagarchive::Writer.open(archive, index: Pathname(index), page_size: 1) do |writer|
      contents.each do |name, data|
        if data.nil?
          writer.add_directory(name, mode: 0o750, mtime_ns: -1)
        elsif name.include?("large")
          writer.add_file(name, ShortReads.new(data), mtime_ns: (2**63) - 1)
        else
          writer.add_file(name, data, codec: :store, mode: 0)
        end
      end
      refute_path_exists archive
      refute_path_exists index
    end
    assert_equal File.size(archive), info.archive_size
    [[archive], [archive, index]].each do |paths|
      rows = Interop.check(*paths)
      assert_equal(contents.keys.map { |name| name.unpack1("H*") }, rows.map { |row| row["path_hex"] })
      assert_equal(contents.values.map { |data| data && Digest::SHA256.hexdigest(data) },
                   rows.map { |row| row["sha256"] })
      assert_equal [0o750, -1], rows[1].values_at("mode", "mtime_ns")
      assert_equal [nil, (2**63) - 1], rows[2].values_at("mode", "mtime_ns")
    end
    assert_equal %w[a.gga a.ggi], files
  end

  def test_rust_archives_in_ruby
    archive = path("r.gga")
    index = path("r.ggi")
    Interop.run("write", archive, index)
    Gagarchive.open(archive, index:) do |reader|
      assert reader.verify
      rows = Interop.check(archive)
      assert_equal rows.size, reader.entries.count
      rows.zip(reader.entries) do |row, entry|
        assert_equal row["path_hex"], entry.path.unpack1("H*")
        assert_equal row.values_at("kind", "codec", "mode", "mtime_ns"),
                     [entry.kind.to_s, entry.codec.to_s, entry.mode, entry.mtime_ns]
        assert_equal row["sha256"], Digest::SHA256.hexdigest(reader.read(entry.path)) if entry.file?
      end
    end
  end

  def test_failed_or_abandoned_writers_never_publish
    target = path("a.gga")
    writer = nil
    assert_raises(RuntimeError) do
      Gagarchive::Writer.open(target, index: path("a.ggi")) do |opened|
        writer = opened
        writer.add_file("a", "abc")
        raise "stop"
      end
    end
    assert_predicate writer, :closed?
    assert_nil writer.info

    # Swallowing an error inside the block cannot produce a partial archive.
    assert_raises(Gagarchive::UnavailableError) do
      Gagarchive::Writer.open(target) do |opened|
        opened.add_file("b", "abc")
        assert_raises(Gagarchive::MalformedError) { opened.add_file("a", "out of order") }
      end
    end
    writer = Gagarchive::Writer.open(target)
    writer.close
    writer.close
    assert_equal "writer is closed", raised(IOError) { writer.finish }.message
    assert_raises(IOError) { writer.add_file("a", "") }
    # An old value on the stack could keep the writer. The stack of a thread
    # that has ended is gone.
    Thread.new { Gagarchive::Writer.open(target).add_file("a", "abc") && nil }.join
    5.times { GC.start }
    assert_empty files

    File.binwrite(target, "keep")
    assert_raises(Gagarchive::AlreadyExistsError) { Gagarchive::Writer.open(target) }
    other = path("b.gga")
    assert_raises(Gagarchive::AlreadyExistsError) do
      Gagarchive::Writer.open(other) { File.binwrite(other, "raced") }
    end
    assert_equal %w[keep raced], [File.read(target), File.read(other)]
    assert_equal %w[a.gga b.gga], files
  end

  def test_a_failed_output_closes_the_writer
    failure = Errno::EPIPE.new("from the caller")
    [["abc", 300_000], [StringIO.new("x" * 3_000_000), 1]].each do |data, count|
      sink = Broken.new
      sink.failure = failure
      writer = Gagarchive::Writer.open(sink)
      error = raised do
        count.times { |i| writer.add_file(format("%06d", i), data, codec: :store) }
      end
      assert_same failure, error
      error = raised(StandardError) { writer.finish }
      assert_includes [IOError, Gagarchive::CancelledError, Gagarchive::UnavailableError], error.class
      writer.close
    end
    # An input that fails halfway also ends the archive.
    input = Class.new do
      define_method(:read) { |n| (@n = @n.to_i + 1) > 3 ? raise(failure) : "x" * n }
    end
    assert_same failure, raised {
      Gagarchive::Writer.open(path("new.gga")) { |writer| writer.add_file("a", input.new) }
    }
    assert_empty files
  end

  def test_a_failed_output_keeps_its_error_while_another_thread_tries_the_writer
    failure = Errno::ENOSPC.new("from the caller")
    [200_000, 600_000].each do |size|
      release = Queue.new
      reads = 0
      input = Object.new
      input.define_singleton_method(:read) do |length|
        (reads += 1) < 4 ? "x" * length : release.pop(timeout: 10)
      end
      output = Intrusive.new("".b)
      writer = Gagarchive::Writer.open(output)
      second = nil
      output.visit = lambda do
        second = Thread.new { writer.add_file("z", input) }
        second.report_on_exception = false
        # `join` would raise the error of the thread here.
        sleep 0.001 while second.alive? && reads < 4
        raise failure
      end
      error = raised { 3.times { |i| writer.add_file(i.to_s, "x" * size, codec: :store) } }
      release << nil
      assert_same failure, error
      assert_nil error.cause
      assert_equal "writer is already in use", raised(ThreadError) { second.join }.message
      assert_equal 0, reads
      writer.close
    end
  end

  def test_writer_arguments
    Gagarchive::Writer.open(StringIO.new) do |writer|
      input = StringIO.new("untouched")
      assert_raises(ArgumentError) { writer.add_file("a", input, codec: :gzip) }
      assert_raises(TypeError) { writer.add_file("a", input, codec: 5) }
      assert_raises(RangeError) { writer.add_file("a", input, mtime_ns: 2**63) }
      assert_raises(RangeError) { writer.add_file("a", input, mode: 2**16) }
      assert_raises(Gagarchive::MalformedError) { writer.add_file("../a", input) }
      assert_raises(ArgumentError) { writer.add_file("ä".encode("ISO-8859-1"), input) }
      assert_raises(ArgumentError) { writer.add_file("\xff", input) }
      # Permission bits only, and no time that the format uses for "unknown".
      [{ mode: 0o1000 }, { mtime_ns: -(2**63) }].each do |metadata|
        assert_raises(Gagarchive::MalformedError) { writer.add_file("a", input, **metadata) }
        assert_raises(Gagarchive::MalformedError) { writer.add_directory("a", **metadata) }
      end
      assert_raises(Gagarchive::MalformedError) { writer.add_directory("../a") }
      assert_equal 0, input.pos
      # Argument errors precede any output, so the writer remains usable.
      writer.add_file("a".encode("US-ASCII"), "abc")
      entry = writer.add_file("ä".b, "abc")
      assert_equal ["ä", Encoding::UTF_8], [entry.path, entry.path.encoding]
      info = writer.finish
      assert_equal [info, 2], [writer.info, info.entry_count]
    end
    assert_raises(ArgumentError) { Gagarchive::Writer.open(StringIO.new, archive_id: "x") }
    assert_raises(ArgumentError) { Gagarchive::Writer.open(StringIO.new, unknown: 1) }
    id = "00112233-4455-4677-8899-aabbccddeeff"
    assert_raises(Gagarchive::MalformedError) do
      Gagarchive::Writer.open(StringIO.new, archive_id: id.sub("4677", "6677"))
    end
    assert_equal id, Gagarchive::Writer.open(StringIO.new, archive_id: id) { |_| nil }.archive_id
    assert_raises(Gagarchive::MalformedError) { Gagarchive.check_path("../a") }
    assert_nil Gagarchive.check_path("a/b")
  end

  def test_input_is_copied_before_it_can_change
    data = "x" * 5_000_000
    sink = Class.new(StringIO) do
      define_method(:write) do |block|
        data.replace("changed")
        super(block)
      end
    end
    output = sink.new("".b)
    Gagarchive::Writer.open(output) { |writer| writer.add_file("a", data, codec: :store) }
    assert_equal "changed", data
    assert_equal "x" * 5_000_000, Gagarchive.open(output).read("a")
  end

  def test_limits_apply_to_untrusted_archives
    data = archive { |writer| writer.add_file("zeros", Zeros.new(50 << 20)) }
    Gagarchive.open(memory(data), max_output_bytes: 1 << 20) do |reader|
      assert_raises(Gagarchive::ResourceLimitError) { reader.read("zeros") }
      assert_raises(Gagarchive::ResourceLimitError) { reader.each_chunk("zeros") { |_| nil } }
    end
    assert_raises(Gagarchive::ResourceLimitError) { Gagarchive.open(memory(data), max_root_bytes: 1) }
    assert_raises(RangeError) { Gagarchive.open(memory(data), max_root_bytes: -1) }
    # The claimed size of a file is not trusted either.
    entry = Gagarchive.open(memory(data)).lookup("zeros")
    assert_equal 50 << 20, entry.original_size
  end

  def test_errors_form_one_hierarchy
    Gagarchive.constants.grep(/Error\z/).each do |name|
      assert_operator Gagarchive.const_get(name), :<=, Gagarchive::Error
    end
    error = raised(Gagarchive::NotFoundError) { Gagarchive.open(memory(vector("single.gga"))).read("x") }
    assert_kind_of StandardError, error
    assert_includes error.backtrace.first, "gagarchive/reader.rb"
    assert_nil error.reason
    assert_raises(NameError) { Gagarchive::Native }
  end
end
