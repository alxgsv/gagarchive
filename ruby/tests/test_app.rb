# frozen_string_literal: true

# The Application API on local archives, without the command gaga or AWS.

require_relative "helper"
require "pathname"

class AppTest < GagarchiveTest
  App = Gagarchive::App
  # Number of 1 MiB files in the big fixture.
  BIG = 200
  PATHS = ["2024", "2024-", "2024/[a]*", "2024/birthday.jpg", "2024/empty", "🐣"].freeze

  def packed
    path("photos.gga").tap { |archive| App.pack(tree, archive, index: true) }
  end

  # Enough incompressible input to interrupt.
  def big
    root = path("big")
    Dir.mkdir(root)
    block = Random.bytes(1 << 20)
    BIG.times { |i| File.binwrite(File.join(root, format("%03d", i)), block) }
    root
  end

  def listed(archive, selection = nil)
    App.list_entries(archive, selection).map(&:path)
  end

  def test_round_trip
    source = tree
    archive = path("photos.gga")
    index = path("photos.ggi")
    report = App.pack(source, Pathname(archive), index: true)
    assert_equal 6, report.entries
    assert_equal [archive, index].map { |file| File.size(file) }, [report.archive_size, report.index_size]
    assert_equal PATHS, listed(archive)
    assert_equal(PATHS, App.list_entries(archive, batch_size: 1).map(&:path))
    result = App.verify(archive)
    assert_equal report.archive_id, result.info.archive_id
    assert_equal 6, result.progress.completed_entries

    App.extract(archive, path("out"))
    assert_equal snapshot(source), snapshot(path("out"))

    # The Format API and the Rust library read the same archive.
    Gagarchive.open(archive, index:) do |reader|
      assert_equal PATHS, reader.entries.map(&:path)
      assert_equal "*" * 150_000, reader.read("2024/birthday.jpg")
    end
    rows = Interop.check(archive, index)
    assert_equal(PATHS.map { |name| name.unpack1("H*") }, rows.map { |row| row["path_hex"] })
  end

  def test_compression
    source = tree
    sizes = %i[auto store zstd].to_h do |name|
      App.pack(source, path("#{name}.gga"), compression: name)
      [name, File.size(path("#{name}.gga"))]
    end
    assert_operator sizes[:zstd], :<, sizes[:store]
    assert_equal %w[auto.gga photos store.gga zstd.gga], files
    assert_raises(ArgumentError) { App.pack(source, path("x.gga"), compression: :gzip) }
    assert_raises(TypeError) { App.pack(source, path("x.gga"), limits: 5) }
    assert_raises(TypeError) { App.pack(source, path("x.gga"), cancel: 5) }
    assert_raises(TypeError) { App.pack(source, nil) }
    refute_path_exists path("x.gga")
  end

  def test_build_index
    archive = packed
    original = path("photos.ggi")
    assert_raises(Gagarchive::AlreadyExistsError) { App.build_index(archive) }
    report = App.build_index(archive, path("copy.ggi"))
    assert_equal path("copy.ggi"), report.destination
    assert_equal Encoding.find("filesystem"), report.destination.encoding
    assert_equal File.binread(original), File.binread(report.destination)
    File.unlink(original)
    assert_equal original, App.build_index(archive).destination
  end

  def test_listing_and_extraction_share_selections
    archive = packed
    original = snapshot(path("photos"))
    {
      App::Selection.new(["2024"]) => ["2024", *PATHS[2..4]],
      App::Selection.new(["2024/[[]a]*"]) => ["2024/[a]*"],
      App::Selection.new(["2024/*.jpg", "🐣"]) => ["2024/birthday.jpg", "🐣"],
      App::Selection.literal(["2024/[a]*"]) => ["2024/[a]*"],
      App::Selection.literal(["2024-".b]) => ["2024-"]
    }.each_with_index do |(selection, expected), i|
      assert_equal expected, listed(archive, selection)
      App.extract(archive, path("out#{i}"), selection)
      extracted = snapshot(path("out#{i}"))
      parents = expected.any? { |name| name.start_with?("2024/") } ? ["2024"] : []
      assert_equal (expected | parents).sort, extracted.keys.sort
      expected.each { |name| assert_equal original[name], extracted[name] }
    end
  end

  def test_selection_errors
    archive = packed
    %i[new literal].each do |make|
      assert_raises(TypeError) { App::Selection.public_send(make, "2024") }
      assert_raises(TypeError) { App::Selection.public_send(make, [5]) }
      assert_raises(ArgumentError) { App::Selection.public_send(make, ["\xff"]) }
      assert_kind_of Gagarchive::Error, raised { App::Selection.public_send(make, ["../escape"]) }
    end
    [App::Selection.new(["*.png"]), App::Selection.literal(["missing"])].each do |selection|
      assert_raises(Gagarchive::NotFoundError) { listed(archive, selection) }
      assert_raises(Gagarchive::NotFoundError) { App.extract(archive, path("out"), selection) }
    end
    refute_path_exists path("out")
  end

  def test_existing_files_and_damage
    archive = packed
    before = File.binread(archive)
    assert_raises(Gagarchive::AlreadyExistsError) { App.pack(path("photos"), archive) }
    assert_equal before, File.binread(archive)
    Dir.mkdir(path("out"))
    File.write(path("out", "2024-"), "keep")
    assert_raises(Gagarchive::AlreadyExistsError) { App.extract(archive, path("out")) }
    assert_equal "keep", File.read(path("out", "2024-"))

    offset = Gagarchive.open(archive) { |reader| reader.lookup("2024/[a]*").data_offset }
    before.setbyte(offset, before.getbyte(offset) ^ 1)
    File.binwrite(archive, before)
    assert_equal :integrity, raised(Gagarchive::IntegrityError) { App.verify(archive) }.kind
    assert_raises(Gagarchive::IntegrityError) { App.extract(archive, path("damaged")) }
    error = raised(Gagarchive::UnavailableError) { App.verify(path("missing.gga")) }
    assert_instance_of Errno::ENOENT, error.cause
  end

  def test_limits
    archive = packed
    limits = App::Limits.new(max_output_bytes: 100)
    assert_raises(Gagarchive::ResourceLimitError) { App.extract(archive, path("out"), limits:) }
    limits = App::Limits.new(max_entries: 2)
    assert_raises(Gagarchive::ResourceLimitError) { App.verify(archive, limits:) }
    assert_raises(ArgumentError) { App::Limits.new(max_bytes: 1) }
  end

  def test_embedded_only
    archive = packed
    File.write(path("photos.ggi"), "damaged")
    assert_kind_of Gagarchive::Error, raised { App.verify(archive) }
    assert App.verify(App::Source.local(archive, embedded_only: true))
    assert_raises(NoMethodError) { App::Source.new }
  end

  def test_progress_is_batched
    seen = []
    caller = Thread.current
    source = big
    started = clock
    App.pack(source, path("big.gga")) do |progress|
      assert_same caller, Thread.current
      seen << progress
    end
    elapsed = clock - started
    assert_equal BIG, seen.last.completed_entries
    assert_operator seen.last.input_bytes, :>=, BIG << 20
    assert_equal seen.map(&:input_bytes).sort, seen.map(&:input_bytes)
    # At most one call per 50 ms and a last one, however many files there are.
    assert_operator seen.size, :<=, (elapsed / 0.05) + 1
  end

  def test_cancellation
    source = big
    destination = path("big.gga")
    token = App::CancellationToken.new
    refute_predicate token, :cancelled?
    error = raised(Gagarchive::CancelledError) do
      App.pack(source, destination, cancel: token) { |_| token.cancel }
    end
    assert_equal :cancelled, error.kind
    assert_predicate token, :cancelled?

    token = App::CancellationToken.new
    thread = Thread.new { sleep(0.02) && token.cancel }
    assert_raises(Gagarchive::CancelledError) { App.pack(source, destination, cancel: token) }
    thread.join
    assert_raises(Gagarchive::CancelledError) { App.pack(source, destination, cancel: token) }
    assert_equal %w[big], files
  end

  def test_exceptions_of_a_progress_block
    source = big
    token = App::CancellationToken.new
    failure = LookupFailure.new("stop here")
    error = raised { App.pack(source, path("big.gga"), cancel: token) { |_| raise failure } }
    assert_same failure, error
    # The operation had stopped and cleaned up before that.
    assert_predicate token, :cancelled?
    assert_equal %w[big], files
  end
  LookupFailure = Class.new(StandardError)

  def test_listings_can_be_abandoned_or_cancelled
    archive = packed
    entries = App.list_entries(archive, batch_size: 1)
    assert_kind_of Enumerator, entries
    assert_equal PATHS.first(2), [entries.next.path, entries.next.path]
    assert_equal PATHS, entries.map(&:path)
    assert_equal PATHS.first(2), entries.lazy.map(&:path).first(2)
    [0, -1].each { |size| assert_raises(ArgumentError) { App.list_entries(archive, batch_size: size) } }
    assert_raises(TypeError) { App.list_entries(5) }
    token = App::CancellationToken.new
    token.cancel
    assert_raises(Gagarchive::CancelledError) { App.list_entries(archive, cancel: token).to_a }
  end

  def test_listings_leave_a_shared_token_alone
    archive = packed
    token = App::CancellationToken.new
    App.list_entries(archive, batch_size: 1, cancel: token) { |_| break }
    App.list_entries(archive, batch_size: 1, cancel: token).next
    assert_raises(LookupFailure) do
      App.list_entries(archive, cancel: token) { |_| raise LookupFailure }
    end
    assert_equal PATHS.size, App.list_entries(archive, cancel: token).count
    GC.start
    refute_predicate token, :cancelled?

    Gagarchive::Writer.open(path("many.gga")) do |writer|
      100.times { |i| writer.add_file(format("%02d", i), "") }
    end
    # Cancellation takes effect at once, whatever has been read ahead.
    [1, 7, 1000].each do |batch_size|
      token = App::CancellationToken.new
      seen = 0
      assert_raises(Gagarchive::CancelledError) do
        App.list_entries(path("many.gga"), batch_size:, cancel: token) do |_|
          seen += 1
          token.cancel if seen == 3
        end
      end
      assert_equal 3, seen
    end
  end

  def test_a_job_pauses_and_resumes
    source = big
    jobs = App::PackJobs.new(path("jobs"))
    job = jobs.create(source, path("big.gga"), index: true)
    other = App::PackJobs.new(path("jobs")).open(job.id)
    assert_equal BIG, other.status.total_entries

    assert_raises(Gagarchive::CancelledError) { job.resume { |_| other.pause } }
    status = other.status
    refute status.running
    assert_includes 1...BIG, status.completed_entries
    assert_operator status.durable_bytes, :>, 0
    assert_equal path("big.gga"), status.destination
    refute_path_exists status.destination
    assert_equal [job.id], jobs.list.map(&:id)

    assert_equal BIG, other.resume.entries
    assert_equal :completed, job.status.phase
    App.extract(status.destination, path("out"))
    assert_equal snapshot(source), snapshot(path("out"))
  end

  def test_a_cancelled_job
    jobs = App::PackJobs.new(path("jobs"))
    job = jobs.create(tree, path("a.gga"))
    job.cancel
    assert_equal [[job.id, :cancelled]], jobs.list.map { |status| [status.id, status.phase] }
    assert_equal :cancelled, raised(Gagarchive::Error) { job.resume }.reason
    refute_path_exists path("a.gga")
    assert_raises(Gagarchive::Error) { jobs.open("missing") }
  end

  CREATE = <<~'RUBY'
    require "gagarchive"
    source, destination, root = ARGV
    job = Gagarchive::App::PackJobs.new(root).create(source, destination)
    $stdout.sync = true
    puts job.id
    job.resume { |progress| puts progress.completed_entries }
  RUBY
  RESUME = <<~'RUBY'
    require "gagarchive"
    root, id = ARGV
    job = Gagarchive::App::PackJobs.new(root).open(id)
    puts job.status.completed_entries, job.resume.entries
  RUBY

  def test_a_job_resumes_in_a_new_process_after_a_kill
    source = big
    destination = path("big.gga")
    first = spawn(CREATE, source, destination, path("jobs"))
    id = first.gets.chomp
    nil while first.gets.to_i.zero?
    Process.kill(:KILL, first.pid)
    first.close
    refute_path_exists destination
    status, = App::PackJobs.new(path("jobs")).list
    assert_equal [id, false], [status.id, status.running]

    reused, entries = ruby(RESUME, path("jobs"), id).split.map(&:to_i)
    assert_equal BIG, entries
    assert_includes 1...BIG, reused
    App.extract(destination, path("out"))
    assert_equal snapshot(source), snapshot(path("out"))
  end

  def test_a_busy_job_has_a_reason
    job = App::PackJobs.new(path("jobs")).create(big, path("big.gga"))
    reasons = []
    job.resume { |_| reasons << raised(Gagarchive::Error) { job.resume }.reason if reasons.empty? }
    assert_equal [:busy], reasons
  end

  def test_a_changed_source_is_reported
    source = tree
    job = App::PackJobs.new(path("jobs")).create(source, path("a.gga"))
    File.write(File.join(source, "2024-"), "changed")
    assert_raises(Gagarchive::SourceChangedError) { job.resume }
    refute_path_exists path("a.gga")
  end

  def test_http_sources
    skip "built without HTTP support" unless NATIVE::HTTP

    archive = packed
    server = serve("serve-http", archive)
    source = App::Source.http(server.url, retries: 0, timeout: 5)
    assert_equal PATHS, listed(source)
    App.extract(source, path("out"))
    assert_equal snapshot(path("photos")), snapshot(path("out"))
    assert_raises(ArgumentError) { App::Source.http(server.url, timeout: -1) }
    @servers.pop.stop
    error = raised(Gagarchive::UnavailableError) { App.verify(source) }
    shown = "#{error.full_message} #{error.inspect} #{error.cause.inspect} #{source.inspect}"
    refute_match(/private123|127\.0\.0\.1/, shown.gsub(/^.*test_app.*$/, ""))
  end

  def test_without_http_support
    skip "built with HTTP support" if NATIVE::HTTP

    assert_raises(Gagarchive::UnsupportedError) { App::Source.http("http://127.0.0.1/a.gga") }
  end

  def test_local_use_needs_no_configuration
    code = 'require "gagarchive"; puts Gagarchive::App.verify(ARGV[0]).info.entry_count'
    env = ENV.to_h.transform_values { nil }.merge(
      "GEM_HOME" => ENV["GEM_HOME"], "GEM_PATH" => ENV["GEM_PATH"],
      "RUBYLIB" => ENV["RUBYLIB"], "PATH" => "/nonexistent", "HOME" => path("nowhere")
    )
    assert_equal "6\n", ruby(code, packed, env:)
  end
end
