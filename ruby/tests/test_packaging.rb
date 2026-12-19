# frozen_string_literal: true

# gagarchive works alone and gains Gagarchive::S3 from a second gem.

require_relative "helper"

class PackagingTest < GagarchiveTest
  VERSION = Gagarchive::VERSION
  PROBE = <<~'RUBY'
    require "gagarchive"
    begin
      require "gagarchive/s3"
      puts "S3 support"
    rescue LoadError => error
      puts error.message
      puts error.cause&.message
    end
    puts Gagarchive::App::Limits.new.class
    puts $LOADED_FEATURES.grep(/native\.(bundle|so)\z/)
  RUBY

  # Return what was shown and which native modules were loaded.
  def probe(setup = "", **options)
    lines = ruby(setup + PROBE, **options).lines(chomp: true)
    assert_includes lines, "Gagarchive::App::Limits"
    [lines.first, lines.grep(%r{/native\.})]
  end

  def test_versions_agree
    manifest = File.read(File.join(ROOT, "ruby/Cargo.toml"))
    assert_equal manifest[/^version = "(.*)"$/, 1], VERSION
    assert_equal VERSION, NATIVE::VERSION
    spec = Gem.loaded_specs.fetch("gagarchive")
    assert_equal VERSION, spec.version.to_s
    assert_empty spec.runtime_dependencies
    return unless NATIVE::S3

    assert_equal VERSION, GagarchiveS3::VERSION
    full = Gem.loaded_specs.fetch("gagarchive-s3")
    assert_equal ["gagarchive (= #{VERSION})"], full.runtime_dependencies.map(&:to_s)
    assert_equal VERSION, full.version.to_s
  end

  # A packing job resumes only with the Zstandard version that started it.
  def test_shared_dependencies_agree_with_the_command
    versions = %w[Cargo.lock python/Cargo.lock ruby/Cargo.lock].map do |name|
      File.read(File.join(ROOT, name)).scan(/^name = "(zstd[^"]*)"\nversion = "([^"]*)"/).to_h
    end
    assert_equal 1, versions.uniq.size
    assert_equal %w[zstd-safe zstd-sys], versions[0].keys.sort
  end

  def test_the_installed_gems_are_complete
    spec = Gem.loaded_specs.fetch("gagarchive")
    assert spec.gem_dir.start_with?(ENV.fetch("GEM_HOME")), spec.gem_dir
    source = File.join(ROOT, "ruby")
    expected = Dir.glob("{lib,sig}/**/*.{rb,rbs}", base: source) << "README.md"
    installed = Dir.glob("**/*", base: spec.gem_dir).select { |file| File.file?(File.join(spec.gem_dir, file)) }
    modules, others = installed.partition { |file| file.match?(%r{\Alib/gagarchive/\d+\.\d+/native\.}) }
    assert_equal expected.sort, others.sort
    assert_equal 1, modules.size
    expected.each { |file| assert_equal File.read(File.join(source, file)), File.read(File.join(spec.gem_dir, file)) }
    assert spec.required_ruby_version.satisfied_by?(Gem.ruby_version)
    next_version = Gem::Version.new(RUBY_VERSION[/\A\d+\.\d+/] + ".0").bump
    refute spec.required_ruby_version.satisfied_by?(next_version)
  end

  def test_exactly_one_native_module_is_loaded
    shown, modules = probe
    assert_equal 1, modules.size
    if NATIVE::S3
      assert_equal "S3 support", shown
      assert_match %r{/gagarchive-s3-#{Regexp.escape(VERSION)}[^/]*/lib/gagarchive_s3/}, modules[0]
    else
      assert_equal "gagarchive has no S3 support. Install it with gem install gagarchive-s3 " \
                   "-v #{VERSION}", shown
    end
  end

  # Return the options for a Ruby that finds another gem named gagarchive-s3.
  def with_gem(version, library, native = nil)
    dir = path("gems")
    root = File.join(dir, "gems/gagarchive-s3-#{version}")
    FileUtils.mkdir_p([File.join(dir, "specifications"), File.join(root, "lib/gagarchive_s3")])
    File.write(File.join(root, "lib/gagarchive_s3.rb"), library)
    FileUtils.cp_r(native, File.join(root, "lib/gagarchive_s3")) if native
    spec = Gem::Specification.new("gagarchive-s3", version) do |s|
      s.summary = s.author = "test"
      s.files = ["lib/gagarchive_s3.rb"]
    end
    File.write(File.join(dir, "specifications/gagarchive-s3-#{version}.gemspec"), spec.to_ruby)
    { env: { "GEM_HOME" => dir, "GEM_PATH" => [dir, only_base].join(File::PATH_SEPARATOR) } }
  end

  # A gem directory without the real gagarchive-s3.
  def only_base
    home = Gem.loaded_specs.fetch("gagarchive").base_dir
    return home unless NATIVE::S3

    %w[gems specifications].each do |kind|
      FileUtils.mkdir_p(path("base", kind))
      name = Dir.children(File.join(home, kind)).grep(/\Agagarchive-\d/).first
      FileUtils.ln_sf(File.join(home, kind, name), path("base", kind))
    end
    path("base")
  end

  def test_other_versions_are_not_mixed
    shown, modules = probe(**with_gem("0.0.9", "raise 'must not be loaded'"))
    assert_match(/\Agagarchive-s3 0\.0\.9 does not match gagarchive #{Regexp.escape(VERSION)}\./, shown)
    assert_equal 1, modules.size
  end

  # A file on the load path without a gem tells its own version.
  def test_other_versions_on_the_load_path_are_not_mixed
    FileUtils.mkdir_p(path("lib"))
    File.write(path("lib/gagarchive_s3.rb"), 'module GagarchiveS3; VERSION = "0.0.8"; end')
    env = { "GEM_HOME" => only_base, "GEM_PATH" => only_base, "RUBYLIB" => path("lib") }
    shown, modules = probe(env:)
    assert_match(/\Agagarchive-s3 0\.0\.8 does not match gagarchive #{Regexp.escape(VERSION)}\./, shown)
    assert_equal 1, modules.size
  end

  def test_a_broken_gem_leaves_local_use_working
    library = <<~RUBY
      module GagarchiveS3
        VERSION = "#{VERSION}"
        def self.load_native(_) = raise(LoadError, "cannot load library")
      end
    RUBY
    shown, modules = probe(**with_gem(VERSION, library))
    assert_equal "cannot load library", shown
    assert_equal 1, modules.size
  end

  def test_a_gem_without_s3_support_is_explained
    library = File.read(File.join(ROOT, "ruby/s3/lib/gagarchive_s3.rb"))
    base = Dir.glob(File.join(File.dirname(LIBRARY), "gagarchive/[0-9]*"))
    shown, modules = probe(**with_gem(VERSION, library, base))
    assert_equal "this gagarchive-s3 was built without S3 support", shown
    # A second module would define a second set of classes.
    assert_equal 1, modules.size
    assert_includes modules[0], "gagarchive_s3/"
  end
end
