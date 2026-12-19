# frozen_string_literal: true

module Gagarchive
  # Writes an archive from entries in byte order of their complete paths, with
  # each directory before its contents.
  #
  # A path is written to a private file beside it and appears only when the
  # archive is complete. Existing files are never replaced. IO objects are
  # borrowed and receive bytes as they are produced.
  class Writer
    # Identity and size once the archive is finished, otherwise nil.
    attr_reader :info

    # Yield a writer, finish the archive at the end of the block and return its
    # ArchiveInfo. An exception, `break`, `return` or `throw` abandons the
    # archive instead. Without a block, return the writer.
    def self.open(archive, **options)
      writer = new(archive, **options)
      return writer unless block_given?

      begin
        yield writer
        writer.finish unless writer.closed?
        writer.info
      ensure
        writer.close
      end
    end

    def initialize(archive, index: nil, archive_id: nil, page_size: nil, zstd_level: nil)
      archive, archive_io = WritableIO.wrap(archive)
      index, index_io = WritableIO.wrap(index) unless index.nil?
      @sinks = [archive_io, index_io].freeze
      @native = Native::Writer.new(archive, index, archive_id, page_size, zstd_level)
    end

    # The UUID of the new archive.
    def archive_id
      @native.archive_id
    end

    # Add a file from a String or from an object with `read(length)`, which is
    # read to its end and stays open. Return the new Entry.
    def add_file(path, data, codec: :zstd, mode: nil, mtime_ns: nil)
      exclusively do
        Native::Writer.check(path, codec, mode, mtime_ns)
        input = data.is_a?(String) ? StringInput.new(data) : InputIO.new(data)
        head = input.head
        next add(path, head, codec, mode, mtime_ns) if head.bytesize < Native::BLOCK

        task = @native.add_stream(path, head, codec, mode, mtime_ns)
        Operations.run(task, [input], @sinks)
      end
    end

    # Add a directory and return the new Entry.
    def add_directory(path, mode: nil, mtime_ns: nil)
      exclusively do
        Native::Writer.check(path, :store, mode, mtime_ns)
        add(path, nil, :store, mode, mtime_ns)
      end
    end

    # Write everything added so far to the outputs and return the sizes.
    def checkpoint
      WritePosition.new(*exclusively { Operations.run(@native.checkpoint, [], @sinks) })
    end

    # Complete the archive and return its ArchiveInfo.
    def finish
      @info = ArchiveInfo.new(*exclusively { Operations.run(@native.finish, [], @sinks) })
    end

    # Abandon an unfinished archive. Nothing appears at its path, but bytes
    # already sent to an IO object stay there. Any thread can do this. A call
    # that is adding a large file or finishing then raises CancelledError.
    def close
      @native.close
      nil
    end

    # Whether the archive has been finished or abandoned.
    def closed?
      @native.closed?
    end

    private

    # Refuse other threads and callbacks, also while Ruby code reads the input
    # or writes the output. `close` does without, as nothing can follow it.
    def exclusively
      entered = @native.enter
      yield
    ensure
      @native.leave if entered
    end

    def add(...)
      entry = @native.add(...)
      @sinks.each_with_index { |sink, number| drain(sink, number) if sink }
      entry
    end

    def drain(sink, number)
      data = @native.output(number)
      sink.write(data) if data
      written = true
    ensure
      # Part of the output is lost, so the archive can no longer be completed.
      @native.close unless written
    end
  end
end
