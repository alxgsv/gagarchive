# frozen_string_literal: true

# Reads and writes Gagarchive files and packs directories.
#
# Gagarchive.open, Gagarchive.open_index and Gagarchive::Writer are the Format
# API. Gagarchive::App works with directories. `require "gagarchive/s3"` adds
# Gagarchive::S3 if the gem gagarchive-s3 is installed.
module Gagarchive
end

require_relative "gagarchive/version"
require_relative "gagarchive/errors"
require_relative "gagarchive/backend"
Gagarchive.const_get(:Backend).load
require_relative "gagarchive/types"
require_relative "gagarchive/io_objects"
require_relative "gagarchive/entry_stream"
require_relative "gagarchive/reader"
require_relative "gagarchive/writer"
require_relative "gagarchive/app"

module Gagarchive
  private_constant :Native

  # Open an archive for reading, with `index` as its detached index if there is
  # one. Both can be paths, Gagarchive::Bytes or IO objects with `read`, `seek`
  # and `pos`. A String is always a path.
  #
  # Set `max_output_bytes`, `max_root_bytes` and `max_directory_bytes` for
  # untrusted archives. With a block, close the reader afterwards and return the
  # value of the block.
  def self.open(archive, index: nil, **limits, &)
    raise TypeError, "expected an archive" if archive.nil?

    use(Reader.new(archive, index, **limits), &)
  end

  # Open a detached index without its archive. It can list and look up entries.
  def self.open_index(index, **limits, &)
    raise TypeError, "expected an index" if index.nil?

    use(Reader.new(nil, index, **limits), &)
  end

  # Raise MalformedError unless `path` is a valid path inside an archive.
  def self.check_path(path)
    Native.check_path(path)
    nil
  end

  def self.use(reader)
    return reader unless block_given?

    begin
      yield reader
    ensure
      reader.close
    end
  end
  private_class_method :use
end
