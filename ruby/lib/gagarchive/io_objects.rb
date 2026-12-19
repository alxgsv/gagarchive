# frozen_string_literal: true

require "pathname"

module Gagarchive
  # Everything that native code never does itself: use the caller's IO objects,
  # call blocks and wait until an interrupted operation has cleaned up.
  module IOObjects # :nodoc:
    class << self
      def path?(object)
        object.is_a?(String) || object.respond_to?(:to_path)
      end

      # A Pathname also has `read` and `write`, but they open the file anew.
      def supports?(object, *methods)
        !object.is_a?(Pathname) && methods.all? { |name| object.respond_to?(name) }
      end

      # Read up to `length` bytes. Return nil at the end.
      def read(io, length)
        data = io.read(length)
        return if data.nil?
        raise TypeError, "read(length) must return a String or nil" unless data.is_a?(String)
        raise IOError, "read(length) returned more bytes than requested" if data.bytesize > length

        data unless data.empty?
      end

      # Read until there are `length` bytes or the input ends.
      def read_fully(io, length)
        data = read(io, length)
        return data || String.new if data.nil? || data.bytesize == length

        # Some objects return less than requested and tag bytes as text.
        data = String.new(data, capacity: length).force_encoding(Encoding::BINARY)
        while data.bytesize < length && (more = read(io, length - data.bytesize))
          data << more.b
        end
        data
      end
    end
  end
  private_constant :IOObjects

  # A borrowed archive or index. Its size is fixed when it is opened.
  class SeekableIO # :nodoc:
    attr_reader :size

    # Return what the native module needs to know and what it must not touch.
    def self.wrap(object)
      case
      when object.is_a?(Bytes) then [object, nil]
      when IOObjects.supports?(object, :read, :seek, :pos)
        source = new(object)
        [source.size, source]
      when IOObjects.path?(object) then [object, nil]
      else raise TypeError, "expected a path, Gagarchive::Bytes or a seekable IO object"
      end
    end

    def initialize(io)
      @io = io
      @io.seek(0, IO::SEEK_END)
      @size = @io.pos
      raise TypeError, "pos must return an Integer" unless @size.is_a?(Integer)

      @position = Mutex.new
    end

    # Threads can share a reader, so keep each seek together with its reads.
    def read(offset, length)
      # Waiting for itself would be a deadlock.
      raise ThreadError, "IO object used its own reader during a read" if @position.owned?

      @position.synchronize do
        @io.seek(offset)
        IOObjects.read_fully(@io, length)
      end
    end
  end
  private_constant :SeekableIO

  # Contents of a file for the writer.
  class InputIO # :nodoc:
    def initialize(io)
      unless IOObjects.supports?(io, :read)
        raise TypeError, "expected a String or an IO object with read(length)"
      end

      @io = io
    end

    # The first block. Files that end in it are compressed in one go.
    def head
      IOObjects.read_fully(@io, Native::BLOCK)
    end

    def read(_offset, length)
      IOObjects.read(@io, length) || ""
    end
  end
  private_constant :InputIO

  # A large String, passed on in blocks instead of being copied as a whole.
  class StringInput # :nodoc:
    def initialize(data)
      # Changes to the original must not reach the archive halfway through.
      @data = data.frozen? ? data : data.dup.freeze
      @position = 0
    end

    def head
      read(0, Native::BLOCK)
    end

    def read(_offset, length)
      block = @data.byteslice(@position, length)
      @position += block.bytesize
      block
    end
  end
  private_constant :StringInput

  # A borrowed output that is never read, rewound or closed.
  class WritableIO # :nodoc:
    def self.wrap(object)
      case
      when IOObjects.supports?(object, :write) && !object.is_a?(String)
        [true, new(object)]
      when IOObjects.path?(object) then [object, nil]
      else raise TypeError, "expected a path or a writable IO object"
      end
    end

    def initialize(io)
      @io = io
    end

    def write(data)
      until data.empty?
        count = @io.write(data)
        unless count.is_a?(Integer) && count.between?(1, data.bytesize)
          raise TypeError, "write must return the number of bytes it accepted"
        end

        data = data.byteslice(count..)
      end
    end

    def flush
      @io.flush if @io.respond_to?(:flush)
    end
  end
  private_constant :WritableIO

  # Drives the two kinds of native operations.
  module Operations # :nodoc:
    class << self
      # Finish an operation of the Format API with a single result.
      def complete(result, sources)
        while result.is_a?(Native::Operation)
          answer(result, sources)
          result = result.next
        end
        result
      end

      # Call the block until it returns something other than the operation.
      def advance(operation, sources)
        while (item = yield).equal?(operation)
          answer(operation, sources)
        end
        item
      end

      # Wait for a native thread. A block receives the progress on this thread.
      # There are no default values, because Ruby would evaluate them and
      # perhaps handle an interrupt before `ensure` applies.
      def run(task, sources, sinks)
        while (event = task.wait(block_given?))
          case event
          in [:progress, counters] then yield App::Progress.new(*counters)
          in [:read, source, offset, length] then task.reply(sources.fetch(source).read(offset, length))
          in [:write, sink, data] then task.reply(sinks.fetch(sink).write(data))
          in [:flush, sink]
            sinks.fetch(sink).flush
            task.reply(nil)
          end
        end
        finished = true
        result = task.result
        counters = task.progress if block_given?
        yield App::Progress.new(*counters) if counters
        result
      ensure
        stop(task) unless finished
      end

      # Yield the items of a listing, which arrive in batches.
      def list(task, token)
        while (event = task.wait(false))
          event.last.each do |item|
            yield item
            # `wait` raises the error. Nothing read ahead is delivered.
            break if token&.cancelled?
          end
        end
        finished = true
        task.result
      ensure
        stop(task) unless finished
      end

      private

      def answer(operation, sources)
        source = sources.fetch(operation.source)
        operation.supply(source.read(operation.offset, operation.length))
      end

      # An exception, `break`, `throw` or a killed thread leaves an operation
      # behind that may still write files. Wait until it has removed them, even
      # if Ctrl+C is pressed again. Operations that only read end on their own.
      def stop(task)
        Thread.handle_interrupt(Object => :never) do
          raised = nil
          begin
            task.stop
          rescue Exception => error # rubocop:disable Lint/RescueException
            raised ||= error
            retry
          end
          raise raised if raised
        end
      end
    end
  end
  private_constant :Operations
end
