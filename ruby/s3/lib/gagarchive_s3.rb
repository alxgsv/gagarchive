# frozen_string_literal: true

# The native module of gagarchive built with S3 support.
#
# This gem belongs to gagarchive, which loads it in place of its own module. It
# has no API. Use `require "gagarchive/s3"`.
module GagarchiveS3 # :nodoc:
  # The same version as the gem gagarchive.
  VERSION = "0.1.0"

  def self.load_native(abi)
    require_relative "gagarchive_s3/#{abi}/native"
  end
end
