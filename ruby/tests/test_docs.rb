# frozen_string_literal: true

# Run the documented examples as written.

require_relative "helper"

class DocsTest < GagarchiveTest
  README = File.read(File.join(ROOT, "ruby/README.md"))
  BLOCKS = README.scan(/^```ruby\n(.*?)^```$/m).flatten.freeze
  CLOUD = BLOCKS.index { |block| block.include?("gagarchive/s3") }

  def setup
    super
    FileUtils.mkdir_p(path("photos/2024/summer"))
    File.write(path("photos/2024/summer/sea.jpg"), "sea")
    File.write(path("photos/cover.jpg"), "cover")
    File.write(path("photos/notes.txt"), "skip me")
  end

  # Later blocks use the variables of earlier ones.
  def run_blocks(blocks, scope = Object.new.instance_eval { binding })
    output, = capture_io do
      Dir.chdir(@dir) { blocks.each { |block| eval(block, scope, "README.md") } }
    end
    output
  end

  def test_the_example
    output, = capture_io { load File.join(ROOT, "ruby/examples/write.rb"), true }
    assert_includes output, "data/hello file 15"
    assert_includes output, "Hello, archive!"
  end

  def test_local_examples
    output = run_blocks(BLOCKS[0...CLOUD])
    assert_includes output, "notes/b.txt\nabc\nfrom\n"
    assert_includes output, "5 entries"
    assert_equal %w[2024 2024/summer 2024/summer/sea.jpg cover.jpg],
                 snapshot(path("restored")).keys.sort
    assert_path_exists path("large.gga")
  end

  def test_cloud_examples
    skip "gagarchive-s3 is not installed" unless NATIVE::S3

    server = serve("serve-upload")
    ENV.update(server.environment)
    File.write(path("config"), <<~CONFIG)
      [profile backup]
      aws_access_key_id = BACKUP
      aws_secret_access_key = fixture-only
    CONFIG
    ENV["AWS_CONFIG_FILE"] = path("config")
    prepare = 'app = Gagarchive::App; selection = app::Selection.new(["2024", "cover.jpg"])'
    blocks = BLOCKS[CLOUD..].map { |block| block.gsub("s3://my-archive/", "s3://photos/") }
    assert_includes run_blocks([prepare, *blocks]), "would_request"
    expected = snapshot(path("photos")).except("notes.txt")
    assert_equal expected, snapshot(path("restored-from-s3"))
    assert_includes server.state["signers"], "BACKUP"
  end
end
