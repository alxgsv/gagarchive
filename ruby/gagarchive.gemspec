# frozen_string_literal: true

require_relative "lib/gagarchive/version"

# The Rakefile compiles one native module for each version of Ruby. The gem
# works with all versions that it has a module for.
modules = Dir.glob("lib/gagarchive/*/native.*", base: __dir__)
versions = modules.map { |file| Gem::Version.new(File.basename(File.dirname(file))) }.minmax
raise "run rake base first" if modules.empty?

Gem::Specification.new do |spec|
  spec.name = "gagarchive"
  spec.version = Gagarchive::VERSION
  spec.summary = "Read and write Gagarchive files and pack directories"
  spec.homepage = "https://github.com/alxgsv/gagarchive"
  spec.authors = ["Gagarchive contributors"]
  spec.platform = Gem::Platform.local.tap { |platform| platform.version = nil if platform.os == "darwin" }
  spec.required_ruby_version = [">= #{versions[0]}", "< #{Gem::Version.new("#{versions[1]}.0").bump}.dev"]
  spec.files = Dir.glob("{lib,sig}/**/*.{rb,rbs}", base: __dir__) + modules + ["README.md"]
  spec.metadata = { "rubygems_mfa_required" => "true", "source_code_uri" => "#{spec.homepage}/tree/master/ruby" }
end
