# frozen_string_literal: true

# Shared by all tests. They use the installed gems, see ../Rakefile.

require "digest"
require "fileutils"
require "json"
require "minitest/autorun"
require "open3"
require "rbconfig"
require "socket"
require "stringio"
require "tmpdir"
require "gagarchive"

# Without S3 support this fails, and the tests of it are left out.
begin
  require "gagarchive/s3"
rescue LoadError
  raise if ENV["GAGARCHIVE_TEST_S3"]
end

# The results must not depend on the locale.
verbose, $VERBOSE = $VERBOSE, nil
Encoding.default_external = Encoding::UTF_8
$VERBOSE = verbose

# A shell starts background jobs with this signal ignored, and Ruby keeps that.
trap("INT", "DEFAULT")

ROOT = File.expand_path("../..", __dir__)
VECTORS = File.join(ROOT, "tests/vectors")
MANIFEST = JSON.parse(File.read(File.join(VECTORS, "manifest.json")))
LIBRARY = $LOADED_FEATURES.grep(%r{/gagarchive\.rb\z}).first
# Private to the library, but its tests have to know what was loaded.
NATIVE = Gagarchive.const_get(:Native)

abort "install the gem and run rake test" if LIBRARY.start_with?(File.join(ROOT, "ruby/lib/"))
if ENV["PATH"].split(File::PATH_SEPARATOR).any? { |dir| File.executable?(File.join(dir, "gaga")) }
  abort "remove gaga from PATH to test the gem on its own"
end

# Nothing here may find real AWS settings.
ENV.delete_if { |name, _| name.start_with?("AWS_") }
ENV["AWS_CONFIG_FILE"] = ENV["AWS_SHARED_CREDENTIALS_FILE"] = File.join(__dir__, "missing")
ENV["AWS_EC2_METADATA_DISABLED"] = "true"

# An input that returns at most seven bytes per call, as a socket may do.
class ShortReads < StringIO
  def read(length = nil, buffer = nil)
    super(length ? [length, 7].min : 7, buffer)
  end
end

# An endless input of zeros, which compresses to almost nothing.
class Zeros
  def initialize(size = Float::INFINITY)
    @left = size
    @block = ("\0" * (1 << 18)).b.freeze
  end

  def read(length)
    block = @block.byteslice(0, [length, @left].min)
    @left -= block.bytesize
    block
  end
end

# An output that forgets everything.
class Discard
  def write(data)
    data.bytesize
  end
end

# The Rust helper built from ../interop.
module Interop
  PATH = File.expand_path(ENV.fetch("GAGA_INTEROP", "../target/debug/gaga-ruby-interop"), __dir__)
  abort "run cargo build -p gaga-ruby-interop first" unless File.file?(PATH)

  def self.run(*arguments)
    output, errors, status = Open3.capture3(PATH, *arguments.map(&:to_s))
    raise errors unless status.success?

    output
  end

  def self.check(*paths)
    run("check", *paths).lines.map { |line| JSON.parse(line) }
  end
end

# A loopback fixture controlled through the standard input of the helper.
class Server
  attr_reader :url

  def initialize(*arguments)
    @io = IO.popen([Interop::PATH, *arguments.map(&:to_s)], "r+")
    @url = read
  end

  def read
    (@io.gets or raise "fixture server stopped").chomp
  end

  def call(*words)
    @io.puts(words.join(" "))
    @io.flush
    read
  end

  def state(command = "state")
    JSON.parse(call(command))
  end

  def environment(key = "TEST")
    { "AWS_ENDPOINT_URL" => @url, "AWS_ACCESS_KEY_ID" => key,
      "AWS_SECRET_ACCESS_KEY" => "fixture-only", "AWS_MAX_ATTEMPTS" => "1" }
  end

  def stop
    Process.kill(:KILL, @io.pid)
    @io.close
  end
end

# Accepts connections and never answers.
class SilentServer
  attr_reader :url

  def initialize
    @server = TCPServer.new("127.0.0.1", 0)
    @url = "http://127.0.0.1:#{@server.addr[1]}"
    @clients = []
    @thread = Thread.new { loop { @clients << @server.accept } }
  end

  # Return once there has been a request.
  def wait
    sleep 0.001 while @clients.empty?
  end

  def stop
    @thread.kill.join
    [@server, *@clients].each(&:close)
  end
end

class GagarchiveTest < Minitest::Test
  Progress = Gagarchive::App::Progress

  def setup
    @dir = File.realpath(Dir.mktmpdir("gagarchive-"))
    @environment = ENV.to_h
    @servers = []
  end

  # With rake test:types, the signatures refuse a wrong type first.
  def assert_raises(*expected, &)
    wrong = expected.any? { |error| [ArgumentError, TypeError].include?(error) }
    expected << RBS::Test::Tester::TypeError if wrong && defined?(RBS::Test)
    super
  end

  def teardown
    @servers.each(&:stop)
    ENV.replace(@environment)
    FileUtils.remove_entry(@dir)
  end

  def path(*names)
    File.join(@dir, *names)
  end

  def files(dir = @dir)
    Dir.children(dir).sort
  end

  def vector(name)
    File.binread(File.join(VECTORS, name))
  end

  def serve(*arguments)
    server = Server.new(*arguments)
    @servers << server
    server
  end

  def silent_server
    SilentServer.new.tap { |server| @servers << server }
  end

  # Match tests/support/local.rs and add compressible data.
  def tree
    root = path("photos")
    FileUtils.mkdir_p(File.join(root, "2024/empty"))
    File.binwrite(File.join(root, "2024/birthday.jpg"), "*" * 150_000)
    File.binwrite(File.join(root, "2024/[a]*"), "literal")
    File.binwrite(File.join(root, "2024-"), "abc")
    File.binwrite(File.join(root, "🐣"), "")
    File.chmod(0o640, File.join(root, "2024-"))
    time = Time.at(1_700_000_000, 123_456_789, :nsec)
    File.utime(time, time, File.join(root, "2024-"))
    root
  end

  # Contents, permission bits and exact modification times.
  def snapshot(root)
    Dir.glob("**/*", File::FNM_DOTMATCH, base: root).reject { |name| name.end_with?(".") }
       .to_h do |name|
      stat = File.stat(File.join(root, name))
      data = File.binread(File.join(root, name)) if stat.file?
      [name, [data, stat.mode & 0o777, stat.mtime]]
    end
  end

  def archive(contents = nil)
    output = StringIO.new("".b)
    Gagarchive::Writer.open(output) do |writer|
      contents&.each { |path, data| writer.add_file(path, data) }
      yield writer if block_given?
    end
    output.string
  end

  def memory(data)
    Gagarchive::Bytes.new(data)
  end

  # Return the exception itself. assert_raises accepts no expected object.
  def raised(expected = Exception)
    assert_raises(expected) { yield }
  end

  def clock
    Process.clock_gettime(Process::CLOCK_MONOTONIC)
  end

  # Start a separate Ruby that uses the same installed gems.
  def spawn(code, *arguments, env: {})
    IO.popen([env, RbConfig.ruby, "-W", "-e", code, *arguments.map(&:to_s), { err: %i[child out] }],
             "r+")
  end

  # Run one to its end. A hang or a crash fails the test.
  def ruby(code, *arguments, env: {}, limit: 120)
    process = spawn(code, *arguments, env:)
    process.close_write
    watch = Thread.new do
      sleep limit
      Process.kill(:KILL, process.pid)
    end
    output = process.read
    watch.kill.join
    process.close
    assert_predicate $?, :success?, output
    output
  end
end
