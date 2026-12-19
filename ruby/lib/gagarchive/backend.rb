# frozen_string_literal: true

require_relative "version"

module Gagarchive
  # Loads exactly one native module.
  #
  # The module in gagarchive-s3 is the one in gagarchive built with S3 support.
  # It replaces that one as a whole, because two native modules cannot share
  # classes such as App::Source and App::CancellationToken.
  module Backend # :nodoc:
    HINT = "Install it with gem install gagarchive-s3 -v #{VERSION}"
    RUBY_ABI = RUBY_VERSION[/\A\d+\.\d+/]

    class << self
      # Why S3 support is unavailable. Local use works regardless.
      attr_reader :s3_error

      def load
        @s3_error = load_with_s3
        require_relative "#{RUBY_ABI}/native" unless Gagarchive.const_defined?(:Native, false)
        version = Gagarchive.const_get(:Native)::VERSION
        return if version == VERSION

        raise LoadError, "native module #{version} does not match gagarchive #{VERSION}"
      end

      private

      def load_with_s3
        mismatch = activate
        return mismatch if mismatch

        require "gagarchive_s3"
        return mismatched(GagarchiveS3::VERSION) if GagarchiveS3::VERSION != VERSION

        GagarchiveS3.load_native(RUBY_ABI)
        return if Gagarchive.const_get(:Native)::S3

        LoadError.new("this gagarchive-s3 was built without S3 support")
      rescue LoadError => error
        return error unless error.path == "gagarchive_s3"

        LoadError.new("gagarchive has no S3 support. #{HINT}")
      end

      # Choose the matching version among the installed gems.
      def activate
        gem "gagarchive-s3", "= #{VERSION}" if defined?(Gem::Specification)
        nil
      rescue Gem::MissingSpecVersionError
        mismatched(Gem::Specification.find_all_by_name("gagarchive-s3").map(&:version).join(", "))
      rescue Gem::LoadError
        # It can still be on the load path. Otherwise `require` fails.
        nil
      end

      def mismatched(version)
        LoadError.new("gagarchive-s3 #{version} does not match gagarchive #{VERSION}. #{HINT}")
      end
    end
  end
  private_constant :Backend
end
