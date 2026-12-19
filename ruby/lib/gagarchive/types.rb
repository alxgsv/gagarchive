# frozen_string_literal: true

module Gagarchive
  # Identity and size of an archive. `archive_id` is a UUID as a String.
  ArchiveInfo = Data.define(:archive_id, :archive_size, :index_size, :entry_count, :page_count)

  # Logical sizes at a checkpoint. They do not imply durable storage.
  WritePosition =
    Data.define(:archive_offset, :entry_count, :page_count, :page_bytes, :descriptor_bytes)

  # One file or directory of an archive.
  #
  # The native module defines its properties: `path`, `kind` (:file or
  # :directory), `codec` (:store or :zstd), `mode`, `mtime_ns`, `data_offset`,
  # `stored_size`, `original_size` and `content_digest`.
  class Entry
    # :nodoc:
    MEMBERS = %i[path kind codec mode mtime_ns data_offset stored_size original_size
                 content_digest].freeze
    private_constant :MEMBERS

    # The modification time with all of its nanoseconds, or nil if the archive
    # does not record it.
    def mtime
      ns = mtime_ns
      ns && Time.at(ns / 1_000_000_000, ns % 1_000_000_000, :nsec)
    end

    def to_h
      MEMBERS.to_h { |name| [name, public_send(name)] }
    end

    # Supports pattern matching, as in `in {path:, kind: :file}`.
    def deconstruct_keys(_names)
      to_h
    end

    def inspect
      "#<#{self.class} path=#{path.inspect} kind=#{kind.inspect} original_size=#{original_size}>"
    end
  end

  # Application API. Pack directories, list, verify and safely extract archives.
  module App
    # Cumulative counters of one operation.
    Progress = Data.define(:completed_entries, :input_bytes, :output_bytes)
    PackReport = Data.define(:archive_id, :archive_size, :index_size, :entries)
    IndexReport = Data.define(:destination, :info)
    ReadReport = Data.define(:info, :progress)
    PackJobStatus = Data.define(:id, :phase, :running, :pause_requested, :completed_entries,
                                :total_entries, :durable_bytes, :destination)
  end
end
