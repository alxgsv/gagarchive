# frozen_string_literal: true

# Build an archive from entries in memory and read one of them back.
#
# Entries must be added in byte order of their complete paths, with each
# directory before its contents. That is how Ruby sorts UTF-8 strings.

require "gagarchive"
require "stringio"

contents = {
  "data" => nil,
  "data/hello" => "Hello, archive!",
  "data/numbers" => Array(1..1000).join("\n"),
  "naïve 🐣" => ""
}

archive = StringIO.new("".b)
index = StringIO.new("".b)
info = Gagarchive::Writer.open(archive, index:) do |writer|
  contents.sort.each do |path, data|
    data ? writer.add_file(path, data) : writer.add_directory(path)
  end
end
puts "#{info.entry_count} entries in #{info.archive_size} bytes"

Gagarchive.open(archive, index:) do |reader|
  reader.verify
  reader.entries.each { |entry| puts "#{entry.path} #{entry.kind} #{entry.original_size}" }
  puts reader.read("data/hello")
end
