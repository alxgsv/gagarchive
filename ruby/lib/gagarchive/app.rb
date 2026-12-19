# frozen_string_literal: true

module Gagarchive
  # Pack directories, list, verify and safely extract archives.
  #
  # Each call passes the whole request to Rust and runs on a native thread
  # while the caller waits. A block receives the progress on the calling thread,
  # at most every 50 ms and once at the end. An exception, `break` or a killed
  # thread stops the operation, cancels its token and waits until temporary
  # files have been removed. Operations that only read do not wait.
  module App
    # The native module defines `cancel` and `cancelled?`. Any thread can call
    # them. A cancelled token stays cancelled.
    class CancellationToken; end

    # Bounds for work with untrusted archives.
    class Limits
      def self.new(max_entries: nil, max_output_bytes: nil, max_root_bytes: nil,
                   max_directory_bytes: nil)
        Native.limits(max_entries, max_output_bytes, max_root_bytes, max_directory_bytes)
      end
    end

    # A union of paths, directory trees and globs for listing and extraction.
    class Selection
      def self.new(patterns)
        Native.selection(patterns, false)
      end

      # Exact names, which can contain glob characters.
      def self.literal(paths)
        Native.selection(paths, true)
      end
    end

    # An explicit local, HTTP(S) or S3 archive. See also S3::Client#open.
    class Source
      private_class_method :new

      # Use an index file beside the archive unless `embedded_only` is set.
      def self.local(path, embedded_only: false)
        Native.local(path, embedded_only)
      end

      # Contact the server and pin the current object. `timeout` is in seconds.
      def self.http(url, index_url: nil, suffix_bytes: nil, timeout: nil, retries: nil)
        unless Native::HTTP
          raise UnsupportedError.new("this build has no HTTP support", kind: :unsupported)
        end

        task = Native.http(url, index_url, suffix_bytes, timeout, retries)
        Operations.run(task, [], [])
      end
    end

    # Pack a directory and return a PackReport. `compression` is :auto, :store
    # or :zstd. With `index`, also write the index beside the archive.
    def self.pack(source, destination, index: false, compression: :auto,
                  max_inventory_bytes: nil, limits: nil, cancel: nil, &)
      options = [source, destination, index, compression, max_inventory_bytes, limits]
      PackReport.new(*Operations.run(Native.pack(options, cancel), [], [], &))
    end

    # Extract the index of an archive into a file of its own.
    def self.build_index(archive, destination = nil, limits: nil, cancel: nil, &)
      task = Native.build_index(source(archive), destination, limits, cancel)
      destination, info = Operations.run(task, [], [], &)
      IndexReport.new(destination, ArchiveInfo.new(*info))
    end

    # Yield the selected entries in archive order. Without a block, return an
    # Enumerator. Each use of it starts anew.
    def self.list_entries(archive, selection = nil, batch_size: 1000, limits: nil, cancel: nil,
                          &block)
      raise ArgumentError, "batch_size must be positive" unless batch_size.positive?

      archive = source(archive)
      list = lambda do |consumer|
        task = Native.list_entries(archive, selection, batch_size, limits, cancel)
        Operations.list(task, cancel, &consumer)
      end
      return Enumerator.new { |yielder| list.call(yielder.to_proc) } unless block

      list.call(block)
      nil
    end

    # Check every byte and return a ReadReport.
    def self.verify(archive, limits: nil, cancel: nil, &)
      report(Native.verify(source(archive), limits, cancel), &)
    end

    # Extract the selected entries into a new directory, or into an existing
    # one without replacing anything. Return a ReadReport.
    def self.extract(archive, destination, selection = nil, limits: nil, cancel: nil, &)
      report(Native.extract(source(archive), destination, selection, limits, cancel), &)
    end

    class << self
      private

      def source(archive)
        archive.is_a?(Source) ? archive : Source.local(archive)
      end

      def report(task, &)
        info, counters = Operations.run(task, [], [], &)
        ReadReport.new(ArchiveInfo.new(*info), Progress.new(*counters))
      end
    end

    # Durable local packing jobs in a private directory outside the input. The
    # command `gaga` can use the same directory.
    class PackJobs
      def initialize(root)
        @native = Native::PackJobs.new(root)
      end

      # Plan a job. Nothing is packed before PackJob#resume.
      def create(source, destination, index: false, compression: :auto,
                 max_inventory_bytes: nil, limits: nil, cancel: nil)
        options = [source, destination, index, compression, max_inventory_bytes, limits]
        PackJob.new(@native, Operations.run(@native.create(options, cancel), [], []))
      end

      # Find a job, for example one of an earlier process.
      def open(id)
        job = PackJob.new(@native, id)
        job.status
        job
      end

      # Return a PackJobStatus for each job.
      def list
        @native.list.map { |status| PackJobStatus.new(*status) }
      end
    end

    # One packing job. It lives on disk and does not depend on this object.
    class PackJob
      attr_reader :id

      def initialize(native, id) # :nodoc:
        @native = native
        @id = id
      end

      def status
        PackJobStatus.new(*@native.status(@id))
      end

      # Ask the worker to stop. The job can be resumed.
      def pause
        @native.pause(@id)
        nil
      end

      # Start or continue the job and wait for it. Return a PackReport.
      def resume(cancel: nil, &)
        PackReport.new(*Operations.run(@native.resume(@id, cancel), [], [], &))
      end

      # Discard a job that is not running, together with its files.
      def cancel
        @native.cancel(@id)
        nil
      end
    end
  end
end
