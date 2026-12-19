# frozen_string_literal: true

# Compare release builds of the gem and the Rust API on equal work.
#
# Run it from ruby/ with the gem that `rake test:base` installed:
#
#     cargo build --release -p gaga-ruby-interop
#     GEM_HOME=tests/gems/base ruby tests/bench.rb target/release/gaga-ruby-interop ~/some/empty/directory
#
# Both sides read and write the same files and run in alternating order. Each
# method matches the workload of the same name in ../python/interop/src/main.rs.

require "fileutils"
require "gagarchive"
require "open3"

class Bench
  FILES = 100_000
  LARGE = 1 << 30
  RUNS = 7
  WORKLOADS = %i[write_small list read_small stream_large stream_large_file_object
                 verify_large pack].freeze

  def initialize(helper, root)
    @helper = helper
    @root = root
    prepare unless File.exist?(path("small.gga"))
  end

  def path(name) = File.join(@root, name)

  def write_small
    data = "*" * 1024
    Gagarchive::Writer.open(path("ruby-output")) do |writer|
      FILES.times { |i| writer.add_file(format("%06d", i), data, codec: :store) }
    end
  end

  def list
    Gagarchive.open(path("small.gga")) do |reader|
      size = 0
      reader.entries { |entry| size += entry.original_size }
      raise "size" unless size == FILES * 1024
    end
  end

  def read_small
    Gagarchive.open(path("small.gga")) do |reader|
      0.step(FILES - 1, 50) { |i| raise "size" unless reader.read(format("%06d", i)).bytesize == 1024 }
    end
  end

  def drain(reader)
    size = 0
    buffer = +""
    reader.open("large") { |stream| size += buffer.bytesize while stream.read(1 << 20, buffer) }
    raise "size" unless size == LARGE
  ensure
    reader.close
  end

  def stream_large
    drain(Gagarchive.open(path("large.gga")))
  end

  def stream_large_file_object
    File.open(path("large.gga"), "rb") { |file| drain(Gagarchive.open(file)) }
  end

  def verify_large
    Gagarchive.open(path("large.gga"), &:verify)
  end

  def pack
    Gagarchive::App.pack(path("tree"), path("ruby-output"))
  end

  def prepare
    FileUtils.mkdir_p(@root)
    write_small
    File.rename(path("ruby-output"), path("small.gga"))
    block = Random.bytes(1 << 20)
    File.open(path("large"), "wb") { |file| (LARGE >> 20).times { file.write(block) } }
    File.open(path("large"), "rb") do |source|
      Gagarchive::Writer.open(path("large.gga")) { |writer| writer.add_file("large", source, codec: :store) }
    end
    File.unlink(path("large"))
    10_000.times do |i|
      file = path(format("tree/%03d/%06d", i / 100, i))
      FileUtils.mkdir_p(File.dirname(file))
      File.binwrite(file, block.byteslice(i, 16 << 10))
    end
  end

  def rust(name)
    output, status = Open3.capture2(@helper, "bench", name.to_s, @root)
    raise "helper failed" unless status.success?

    Float(output)
  end

  def ruby(name)
    start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    public_send(name)
    Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
  ensure
    FileUtils.rm_f(path("ruby-output"))
  end

  def run
    $stdout.sync = true
    WORKLOADS.each do |name|
      # The first pair only warms the file cache.
      pairs = Array.new(RUNS + 1) { [rust(name), ruby(name)] }.drop(1)
      rust, ruby = pairs.transpose.map { |times| times.sort[RUNS / 2] * 1000 }
      puts format("%-26s%10.1f ms%10.1f ms%8.2fx", name, rust, ruby, ruby / rust)
    end
  end
end

Bench.new(*ARGV).run
