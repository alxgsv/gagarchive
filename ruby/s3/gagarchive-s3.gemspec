# frozen_string_literal: true

require_relative "lib/gagarchive_s3"

modules = Dir.glob("lib/gagarchive_s3/*/native.*", base: __dir__)
versions = modules.map { |file| Gem::Version.new(File.basename(File.dirname(file))) }.minmax
raise "run rake s3 first" if modules.empty?

Gem::Specification.new do |spec|
  spec.name = "gagarchive-s3"
  spec.version = GagarchiveS3::VERSION
  spec.summary = "Amazon S3 support for gagarchive"
  spec.homepage = "https://github.com/alxgsv/gagarchive"
  spec.authors = ["Gagarchive contributors"]
  spec.platform = Gem::Platform.local.tap { |platform| platform.version = nil if platform.os == "darwin" }
  spec.required_ruby_version = [">= #{versions[0]}", "< #{Gem::Version.new("#{versions[1]}.0").bump}.dev"]
  spec.files = ["lib/gagarchive_s3.rb", "README.md"] + modules
  spec.metadata = { "rubygems_mfa_required" => "true", "source_code_uri" => "#{spec.homepage}/tree/master/ruby" }
  # The native module replaces the one in exactly this version.
  spec.add_dependency "gagarchive", GagarchiveS3::VERSION
end
