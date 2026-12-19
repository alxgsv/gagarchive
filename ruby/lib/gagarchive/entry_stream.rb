# frozen_string_literal: true

module Gagarchive
  # The contents of one file as a read-only stream.
  #
  # The last block is delivered only after the digest check, so reaching the
  # end means that the file is intact. A stream that failed keeps raising. All
  # strings are binary. Reader#open creates streams.
  class EntryStream
    include Enumerable

    # The entry that is being read.
    attr_reader :entry
    # Number of bytes read so far.
    attr_reader :pos
    alias tell pos

    # :nodoc:
    def initialize(entry, operation, sources)
      @entry = entry
      @operation = operation
      @sources = sources
      @pos = 0
      @buffer = String.new
      @offset = 0
      @ended = false
    end

    # Read up to `length` bytes, or everything that is left. Like IO#read it
    # returns nil at the end if `length` is positive.
    def read(length = nil, buffer = nil)
      raise ArgumentError, "negative length #{length} given" if length&.negative?

      fill(length || Float::INFINITY)
      data = take(length || available)
      data = nil if data.empty? && length&.positive?
      return data unless buffer

      buffer.replace(data || "".b)
      data && buffer
    end

    # Read at least one byte and at most `length`. Raise EOFError at the end.
    def readpartial(length, buffer = nil)
      raise ArgumentError, "negative length #{length} given" if length.negative?

      fill([length, 1].min)
      raise EOFError, "end of file reached" if length.positive? && available.zero?

      data = take(length)
      buffer ? buffer.replace(data) : data
    end

    # Return the next byte as an Integer, or nil at the end.
    def getbyte
      read(1)&.getbyte(0)
    end

    # Read a line like IO#gets. A negative limit means no limit.
    def gets(separator = $/, limit = nil, chomp: false)
      fill(0)
      separator, limit = $/, separator if separator.is_a?(Integer)
      limit = nil if limit&.negative?
      paragraph = separator == ""
      if paragraph
        skip_newlines
        separator = "\n\n"
      end
      return "".b if limit&.zero?

      line = take(line_size(separator&.b, limit))
      return if line.empty?

      skip_newlines if paragraph
      chomp && separator ? line.chomp(separator.b) : line
    end

    # Yield each line like IO#each_line.
    def each_line(*arguments, **options)
      return enum_for(:each_line, *arguments, **options) unless block_given?

      fill(0)
      raise ArgumentError, "invalid limit: 0 for each_line" if arguments.last == 0

      while (line = gets(*arguments, **options))
        yield line
      end
      self
    end
    alias each each_line

    # Whether all bytes have been read and the digest matched.
    def eof?
      fill(1)
      available.zero?
    end
    alias eof eof?

    # Size of the complete file.
    def size
      @entry.original_size
    end

    # Contents are always binary.
    def binmode
      self
    end

    def external_encoding
      Encoding::BINARY
    end

    # Stop reading and release the source. It can be called more than once.
    def close
      operation, @operation = @operation, nil
      @buffer = String.new
      @offset = 0
      operation&.close
      nil
    end

    def closed?
      @operation.nil?
    end

    def inspect
      "#<#{self.class} #{@entry.path.inspect}#{" (closed)" if closed?}>"
    end

    private

    def available
      @buffer.bytesize - @offset
    end

    # Have `size` bytes ready unless the file ends before. Nothing is lost if
    # an interrupt stops this anywhere, see Native::Operation#block.
    def fill(size)
      raise IOError, "closed stream" if closed?

      until @ended || available >= size
        # The position of the next block in the file.
        position = @pos + available
        block = Operations.advance(@operation, @sources) { @operation.block(position) }
        case
        when block.nil? then @ended = true
        when available.zero? then @buffer, @offset = block, 0
        when @offset.zero? then @buffer << block
        else @buffer, @offset = @buffer.byteslice(@offset..) << block, 0
        end
      end
    end

    def take(length)
      data = @buffer.byteslice(@offset, length)
      @offset += data.bytesize
      @pos += data.bytesize
      data
    end

    # Where the next line ends, counted from the current position.
    def line_size(separator, limit)
      searched = 0
      loop do
        found = separator && @buffer.byteindex(separator, @offset + searched)
        size = found ? found - @offset + separator.bytesize : available
        return [size, limit].compact.min if found || @ended || (limit && available >= limit)

        # The separator can begin in this block and end in the next one.
        searched = [available - (separator ? separator.bytesize - 1 : 0), 0].max
        fill([limit, available + 1].compact.min)
      end
    end

    def skip_newlines
      loop do
        fill(1)
        break unless @buffer.getbyte(@offset) == 10

        take(1)
      end
    end
  end
end
