# frozen_string_literal: true

module Gagarchive
  # Reads an archive, a detached index or both. Threads can share a reader.
  #
  # It opens and closes paths itself. IO objects are borrowed and stay open.
  # Enumerations and streams that have started keep working after `close`.
  class Reader
    BATCH = 1000
    # Blocks for streams, and larger ones for complete files.
    CHUNK = 256 << 10
    PIECE = 4 << 20
    private_constant :BATCH, :CHUNK, :PIECE

    # Use Gagarchive.open or Gagarchive.open_index.
    def initialize(archive, index, max_root_bytes: nil, max_output_bytes: nil,
                   max_directory_bytes: nil)
      archive, archive_io = SeekableIO.wrap(archive) unless archive.nil?
      index, index_io = SeekableIO.wrap(index) unless index.nil?
      @sources = [archive_io, index_io].freeze
      result = Native.open(archive, index, max_root_bytes, max_output_bytes, max_directory_bytes)
      @native = Operations.complete(result, @sources)
    end

    # Identity and size of the archive.
    def info
      ArchiveInfo.new(*@native.info)
    end

    # How archive and index belong together: :embedded, :matched or, if only
    # a detached index is open, :unchecked.
    def pairing
      @native.pairing
    end

    # Find one entry by its exact path. Raise NotFoundError if it is absent.
    def lookup(path)
      Operations.complete(@native.lookup(path), @sources)
    end

    # Yield every entry below a directory in byte order of their paths.
    # Without a block, return an Enumerator. Each use of it starts anew.
    def entries(directory = "", batch_size: BATCH)
      batches = entry_batches(directory, batch_size:)
      unless block_given?
        return Enumerator.new { |yielder| batches.each { |batch| batch.each(&yielder) } }
      end

      batches.each { |batch| batch.each { |entry| yield entry } }
      self
    end

    # Like `entries`, but yield Arrays of up to `batch_size` entries.
    def entry_batches(directory = "", batch_size: BATCH, &block)
      raise ArgumentError, "batch_size must be positive" unless batch_size.positive?

      enumerate(block) { @native.entries(directory, batch_size) }
    end

    # Return the contents of a file as a binary String. Nothing is returned if
    # the digest does not match.
    def read(path)
      operation = @native.blocks(path, PIECE, false)
      data = String.new
      while (block = Operations.advance(operation, @sources) { operation.next })
        data.empty? ? data = block : data << block
      end
      data
    end

    # Yield the contents as binary Strings of about 256 KiB. The last one comes
    # only after the digest check, so if the loop ends, the file is intact.
    def each_chunk(path, &block)
      enumerate(block) { @native.blocks(path, CHUNK, false) }
    end

    # Open a file as an EntryStream. With a block, close it afterwards and
    # return the value of the block.
    def open(path)
      operation = @native.blocks(path, CHUNK, true)
      entry = Operations.advance(operation, @sources) { operation.next }
      stream = EntryStream.new(entry, operation, @sources)
      return stream unless block_given?

      begin
        yield stream
      ensure
        stream.close
      end
    end

    # Write the contents to an IO object and return the entry. Discard the
    # output if this raises.
    def read_to(path, io)
      raise TypeError, "expected a writable IO object" unless IOObjects.supports?(io, :write)

      open(path) do |stream|
        output = WritableIO.new(io)
        while (block = stream.read(CHUNK))
          output.write(block)
        end
        stream.entry
      end
    end

    # Check every byte of the archive, and the index if there is one.
    def verify
      Operations.complete(@native.verify, @sources)
    end

    # Check the index alone.
    def verify_index
      Operations.run(@native.verify_index, @sources, [])
      true
    end

    # Release the sources. It can be called more than once.
    def close
      @native.close
      nil
    end

    def closed?
      @native.closed?
    end

    private

    # Run a new operation for each enumeration, but reject unsuitable
    # arguments at once.
    def enumerate(block, &start)
      operation = start.call
      return each_item(operation, block) if block

      Enumerator.new { |yielder| each_item(start.call, yielder.to_proc) }
    end

    def each_item(operation, block)
      while (item = Operations.advance(operation, @sources) { operation.next })
        block.call(item)
      end
      self
    ensure
      operation.close
    end
  end
end
