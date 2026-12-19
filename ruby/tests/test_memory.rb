# frozen_string_literal: true

# Garbage collection at the worst moments. Each case runs in its own process,
# because a mistake would crash it.

require_relative "helper"

class MemoryTest < GagarchiveTest
  PRELUDE = <<~'RUBY'
    require "gagarchive"
    require "stringio"
    require "tmpdir"
    include Gagarchive

    class Reading
      def initialize(data) = @io = StringIO.new(data)
      def read(length) = "#{@io.read([length, 4096].min)}"
      def seek(*arguments) = @io.seek(*arguments)
      def pos = @io.pos
    end

    class Writing
      attr_reader :data

      def initialize = @data = "".b
      def write(block) = (@data << block[0, 1000]) && [block.bytesize, 1000].min
      def flush = @data = "#{@data}".b
    end

    # Every handle, argument and result is a temporary object.
    def use(dir, round)
      output = Writing.new
      index = Writing.new
      info = Writer.open(output, index:) do |writer|
        writer.add_directory("d#{round}".dup)
        writer.add_file("d#{round}/a", "a" * 1000, codec: :store)
        writer.add_file("d#{round}/b", Reading.new("b" * 700_000), mtime_ns: 2**62)
        writer.checkpoint
      end
      raise "info" unless info.entry_count == 3

      [Bytes, Reading].each do |source|
        Gagarchive.open(source.new(output.data.dup), index: source.new(index.data.dup)) do |reader|
          raise "list" unless reader.entries(batch_size: 1).map { |e| e.path.dup }.size == 3
          raise "read" unless reader.read("d#{round}/b") == "b" * 700_000
          raise "hash" unless reader.lookup("d#{round}/a").to_h[:original_size] == 1000
          raise "time" unless reader.lookup("d#{round}/b").mtime.nsec == 2**62 % 10**9
          reader.open("d#{round}/b") { |io| raise "size" unless io.each_line("", 99_999).sum(&:bytesize) == 700_000 }
          reader.verify
          reader.verify_index
          begin
            reader.lookup("missing#{round}")
          rescue NotFoundError => error
            raise "kind" unless error.kind == :not_found
          end
        end
      end
      file = File.join(dir, "#{round}.gga")
      File.binwrite(file, output.data)
      limits = App::Limits.new(max_entries: 10)
      selection = App::Selection.new(["d#{round}"])
      raise "app" unless App.list_entries(file, selection, batch_size: 1, limits:).map(&:path).size == 3

      reports = []
      App.extract(file, File.join(dir, round.to_s), selection, limits:) { |progress| reports << progress }
      App.verify(file, cancel: App::CancellationToken.new) { |progress| reports << progress }
      raise "progress" unless reports.last.completed_entries == 3

      App.list_entries(file).next
    end
  RUBY

  def test_collections_at_every_allocation
    ruby(<<~'RUBY', limit: 300)
      eval(ENV.fetch("PRELUDE"), binding, "prelude.rb")
      Dir.mktmpdir do |dir|
        use(dir, 0)
        GC.stress = true
        use(dir, 1)
        GC.stress = false
      end
    RUBY
  end

  def ruby(code, *, env: {}, **)
    super(code, *, env: env.merge("PRELUDE" => PRELUDE), **)
  end

  def test_objects_move_during_compaction
    skip "no compaction on this platform" unless GC.respond_to?(:compact)

    ruby(<<~'RUBY', limit: 300)
      eval(ENV.fetch("PRELUDE"), binding, "prelude.rb")
      GC.auto_compact = true
      Dir.mktmpdir do |dir|
        mover = Thread.new { loop { GC.compact; sleep 0.001 } }
        20.times { |round| use(dir, round) }
        mover.kill.join
        reader = Gagarchive.open(Reading.new(Writing.new.tap { |output|
          Writer.open(output) { |writer| writer.add_file("a", "x" * 900_000) }
        }.data))
        entry = reader.lookup("a")
        stream = reader.open("a")
        head = stream.read(10)
        GC.verify_compaction_references(expand_heap: true, toward: :empty)
        raise "moved" unless entry.path == "a" && head == "x" * 10 && stream.read.bytesize == 899_990
      end
    RUBY
  end

  def test_discarded_handles_return_their_memory
    ruby(<<~'RUBY')
      eval(ENV.fetch("PRELUDE"), binding, "prelude.rb")
      def resident = `ps -o rss= -p #{Process.pid}`.to_i >> 10
      data = "".b
      output = StringIO.new(data)
      Writer.open(output) { |w| w.add_file("a", Random.bytes(8 << 20), codec: :store) }
      round = proc do
        reader = Gagarchive.open(Bytes.new(data))
        reader.open("a").read(1)
        reader.entries.next
        raise "read" unless reader.read("a").bytesize == 8 << 20
        Writer.open(StringIO.new).add_file("a", "x" * 100_000)
      end
      10.times(&round)
      before = resident
      150.times(&round)
      # Without any release this would take more than 2 GiB.
      raise "#{before} MiB became #{resident} MiB" if resident > before + 400
    RUBY
  end
end
