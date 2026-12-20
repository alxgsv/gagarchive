# frozen_string_literal: true

# Cloud operations against loopback fixtures. Nothing here contacts AWS.

require_relative "helper"
require "timeout"

return unless NATIVE::S3

class S3Test < GagarchiveTest
  App = Gagarchive::App
  S3 = Gagarchive::S3
  PART = 5 << 20
  TARGET = "s3://photos/archives/photos.gga"

  def start(command, *arguments)
    serve(command, *arguments).tap { |server| ENV.update(server.environment) }
  end

  # Three parts of incompressible data next to the usual small files.
  def big
    root = tree
    Dir.mkdir(File.join(root, "2025"))
    3.times { |i| File.binwrite(File.join(root, "2025/#{i}.raw"), Random.bytes(4 << 20)) }
    root
  end

  def client
    S3::Client.new(region: "eu-west-1")
  end

  def jobs
    S3::UploadJobs.new(path("jobs"))
  end

  # Both published objects must restore exactly the original tree.
  def check_upload(server, source)
    server.call("save", "archives/photos.gga", path("saved.gga"))
    server.call("save", "archives/photos.ggi", path("saved.ggi"))
    assert Gagarchive.open(path("saved.gga"), index: path("saved.ggi"), &:verify)
    App.extract(path("saved.gga"), path("restored"))
    assert_equal snapshot(source), snapshot(path("restored"))
  end

  def test_pack_upload_and_remote_extraction
    server = start("serve-upload")
    source = big
    seen = []
    plan = report = transfer = nil
    client.pack(source, TARGET, part_bytes: PART, work_dir: @dir) do |opened|
      transfer = opened
      plan = transfer.plan
      assert_equal 0, server.state["requests"]
      report = transfer.execute { |progress| seen << progress }
    end
    assert_equal [TARGET, TARGET.sub(/a\z/, "i")], [plan.archive, plan.index]
    assert_equal plan.archive_id, report.archive.archive_id
    assert_equal ["DEEP_ARCHIVE", PART], [plan.storage_class, plan.part_bytes]
    assert_equal 3, report.parts
    assert_operator report.peak_part_bytes, :<=, PART
    assert_equal report.archive.entries, seen.last.completed_entries
    refute_path_exists plan.job_dir
    assert_predicate transfer, :closed?
    assert_raises(IOError) { transfer.execute }
    assert_raises(IOError) { transfer.plan }

    head = client.head(TARGET)
    assert_equal [report.archive.archive_size, plan.archive_id], [head.size, head.archive_id]
    assert_equal report.index_sha256, client.head(plan.index).index_sha256
    objects = client.list_objects("s3://photos/archives/")
    assert_equal [plan.archive, plan.index], objects.map(&:uri).sort

    check_upload(server, source)
    remote = client.open(TARGET)
    selection = App::Selection.new(["2024"])
    assert_includes App.list_entries(remote, selection).map(&:path), "2024/empty"
    App.extract(remote, path("remote"))
    assert_equal snapshot(source), snapshot(path("remote"))

    # Publication never replaces an object.
    assert_raises(Gagarchive::AlreadyExistsError) do
      client.pack(source, TARGET, part_bytes: PART, work_dir: @dir, &:execute)
    end
  end

  def test_closing_an_unused_transfer_removes_its_files
    server = start("serve-upload")
    transfer = client.pack(tree, TARGET, work_dir: @dir)
    directory = transfer.plan.job_dir
    assert_path_exists directory
    transfer.close
    transfer.close
    refute_path_exists directory

    App.pack(path("photos"), path("local.gga"))
    client.upload(path("local.gga"), "s3://photos/archives/", work_dir: @dir) do |upload|
      assert_equal "s3://photos/archives/local.gga", upload.plan.archive
      upload.execute
    end
    server.call("save", "archives/local.gga", path("saved.gga"))
    assert_equal File.binread(path("local.gga")), File.binread(path("saved.gga"))
  end

  CREATE = <<~'RUBY'
    require "gagarchive/s3"
    include Gagarchive
    root, source, target, part = ARGV
    $stdout.sync = true
    client = S3::Client.new(region: "eu-west-1")
    job = S3::UploadJobs.new(root).create_pack(client, source, target, part_bytes: Integer(part))
    begin
      job.resume(client)
    rescue ExpiredSessionError
      puts job.id
    end
    $stdin.gets
    job.resume(S3::Client.new(region: "eu-west-1"))
  RUBY
  RESUME = <<~'RUBY'
    require "gagarchive/s3"
    include Gagarchive
    root, id = ARGV
    job = S3::UploadJobs.new(root).open(id)
    report = job.resume(S3::Client.new(region: job.status.region))
    puts report.sent_bytes, report.reused_bytes, job.status.phase
  RUBY

  def test_a_killed_upload_resumes_in_a_new_process
    server = start("serve-upload")
    source = big
    server.call("expire", 2)
    first = spawn(CREATE, path("jobs"), source, TARGET, PART)
    id = first.gets.chomp
    # S3 stores part 2, but the process dies before it learns that.
    server.call("block")
    first.puts
    server.call("wait")
    Process.kill(:KILL, first.pid)
    first.close
    server.call("release")

    status, = jobs.list
    assert_equal [id, false, true], [status.id, status.running, status.direct_pack]
    assert_equal ["eu-west-1", PART], [status.region, status.confirmed_bytes]
    state = server.state
    accepted = [["archives/photos.gga", 1], ["archives/photos.gga", 2]]
    assert_equal [accepted, []], state.values_at("accepted", "objects")

    sent, reused, phase = ruby(RESUME, path("jobs"), id, env: server.environment("ROTATED")).split
    assert_equal [PART, "completed"], [reused.to_i, phase]
    assert_operator sent.to_i, :>, 0
    state = server.state
    # Only the part without a recorded confirmation was sent again.
    assert_equal([1, 2], [1, 2].map { |n| state["accepted"].count(["archives/photos.gga", n]) })
    assert_equal %w[TEST ROTATED], state["signers"].values_at(0, -1)
    check_upload(server, source)
  end

  def test_an_interrupted_upload_resumes_by_id
    server = start("serve-upload")
    source = big
    job = jobs.create_pack(client, source, TARGET, part_bytes: PART)
    # Interrupt it while S3 holds part 2, not at a moment that depends on speed.
    server.call("hold", 2)
    assert_raises(Interrupt) do
      job.resume(client) do |_|
        next unless job.status.confirmed_bytes.positive?

        server.call("wait")
        raise Interrupt
      end
    end
    server.call("release")
    status = job.status
    refute status.running
    assert_operator status.confirmed_bytes, :>, 0
    _, reused, phase = ruby(RESUME, path("jobs"), job.id).split
    assert_operator reused.to_i, :>=, status.confirmed_bytes
    assert_equal "completed", phase
    check_upload(server, source)
  end

  def test_a_paused_upload
    server = start("serve-upload")
    source = big
    App.pack(source, path("photos.gga"))
    job = jobs.create_upload(client, path("photos.gga"), TARGET, part_bytes: PART)
    # A pause takes effect after the part in flight.
    server.call("hold", 2)
    assert_raises(Gagarchive::CancelledError) do
      job.resume(client) do |_|
        next if job.status.pause_requested

        job.pause
        server.call("release")
      end
    end
    refute job.status.running
    refute_equal :completed, job.status.phase
    assert_empty server.state["objects"]
    assert_operator job.resume(client).sent_bytes, :>, 0
    assert_equal :completed, jobs.open(job.id).status.phase
    check_upload(server, source)
  end

  def test_cancelling_a_job_aborts_its_upload
    server = start("serve-upload")
    job = jobs.create_pack(client, big, TARGET, part_bytes: PART)
    server.call("expire", 2)
    assert_raises(Gagarchive::ExpiredSessionError) { job.resume(client) }
    state = server.state
    refute_empty state["accepted"]
    assert_empty state["deleted"]
    job.cancel(client)
    assert_equal :cancelled, raised(Gagarchive::Error) { job.resume(client) }.reason
    state = server.state
    assert_includes state["deleted"], "archives/photos.gga"
    assert_empty state["objects"]
  end

  def test_an_expired_session_is_actionable
    server = start("serve-upload")
    source = big
    job = jobs.create_pack(client, source, TARGET, part_bytes: PART)
    server.call("expire", 2)
    error = raised(Gagarchive::ExpiredSessionError) { job.resume(client) }
    assert_kind_of Gagarchive::UnavailableError, error
    assert_match(/create a new S3::Client/, error.message)
    refute_includes error.message, "--"
    assert_equal PART, job.status.confirmed_bytes
    ENV.update(server.environment("RENEWED"))
    assert_equal PART, job.resume(client).reused_bytes
    assert_equal "RENEWED", server.state["signers"].last
    check_upload(server, source)
  end

  def test_recover_the_index_of_a_published_archive
    server = start("serve-upload")
    source = tree
    server.call("conflict", "archives/photos.ggi")
    plan = client.pack(source, TARGET, work_dir: @dir) do |transfer|
      assert_raises(Gagarchive::AlreadyExistsError) do
        plan = transfer.plan
        transfer.execute
      end
      plan
    end
    server.call("conflict")
    report = client.recover_index(plan.stage, work_dir: @dir)
    assert_equal [plan.archive, plan.index, plan.archive_id],
                 [report.archive, report.index, report.archive_id]
    refute report.already_published
    check_upload(server, source)
  end

  def test_restore_by_archive_and_version
    # No selection or local job is involved, and planning only reads.
    server = start("serve-restore")
    aws = client
    uri = "s3://photos/lifecycle.gga"
    plan = aws.plan_restore(uri, tier: :standard, days: 7)
    assert_equal [:would_request, :standard, 7, 301],
                 [plan.action, plan.tier, plan.days, plan.restore_bytes]
    assert_equal [:cold, false, nil], [plan.before.state, plan.before.available, plan.before.expires_at]
    version = plan.before.object.version_id
    assert_equal "original", version
    assert_equal %w[HEAD], server.state("trace").map(&:first)

    token = App::CancellationToken.new
    token.cancel
    assert_raises(Gagarchive::CancelledError) { aws.restore(uri, version_id: version, cancel: token) }
    assert_raises(Gagarchive::RestoreRequiredError) { App.verify(aws.open(uri)) }

    assert_equal :accepted, aws.restore(uri, version_id: version, tier: :standard, days: 7).action
    # Another client, such as one in a later process, sees the same state.
    assert_equal :restoring, client.restore_status(uri, version_id: version).state
    again = client.restore(uri, version_id: version)
    assert_equal [:already_in_progress, 0], [again.action, again.restore_bytes]
    server.call("restored")
    status = client.restore_status(uri, version_id: version)
    assert_equal [true, :restored, Time.utc(2099, 1, 1)],
                 [status.available, status.state, status.expires_at]
    assert_equal :already_available, client.restore(uri, version_id: version).action
    assert_raises(Gagarchive::SourceChangedError) { aws.restore_status(uri, version_id: "other") }

    posts = server.state("trace").select { |row| row[0] == "POST" }
    assert_equal 1, posts.size
    assert_includes posts[0][1], "versionId=original"
    assert_includes posts[0][4], "<Days>7</Days>"
    assert_includes posts[0][4], "<Tier>Standard</Tier>"
    error = raised(Gagarchive::AccessDeniedError) { aws.restore("s3://photos/denied.gga") }
    assert_includes error.message, "S3::Client#identity"
  end

  def test_pinned_remote_reads
    start("serve-restore")
    source = client.open("s3://photos/album.gga", version_id: "original",
                                                  index_uri: "s3://photos/album.ggi")
    Gagarchive.open(File.join(VECTORS, "single.gga")) do |reader|
      assert_equal reader.info, App.verify(source).info
      assert_equal reader.entries.to_a, App.list_entries(source).to_a
    end
    assert_raises(Gagarchive::SourceChangedError) do
      client.open("s3://photos/album.gga", version_id: "other")
    end
  end

  def test_objects_are_enumerated
    server = start("serve-restore")
    items = client.list_objects("s3://photos/photos/").to_a
    assert_equal %w[s3://photos/photos/one.gga s3://photos/photos/nested/two.ggi], items.map(&:uri)
    assert_equal [301, "STANDARD"], [items[0].size, items[0].storage_class]
    token = App::CancellationToken.new
    first = client.list_objects("s3://photos/photos/", batch_size: 1, cancel: token) { |o| break o }
    assert_equal items[0], first
    assert_equal items[0], client.list_objects("s3://photos/photos/", cancel: token).next
    refute_predicate token, :cancelled?

    # A whole batch has arrived, but only its first object is delivered.
    seen = []
    stopping = App::CancellationToken.new
    assert_raises(Gagarchive::CancelledError) do
      client.list_objects("s3://photos/photos/", cancel: stopping) do |object|
        seen << object
        stopping.cancel
      end
    end
    assert_equal items.first(1), seen

    # A cancelled token prevents even the first request.
    before = server.state("trace").size
    token.cancel
    assert_raises(Gagarchive::CancelledError) { client.open("s3://photos/denied.gga", cancel: token) }
    assert_equal before, server.state("trace").size
  end

  def test_hints_name_the_ruby_api
    server = TCPServer.new("127.0.0.1", 0)
    thread = Thread.new do
      loop do
        socket = server.accept
        nil until socket.gets.to_s.strip.empty?
        socket.write("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nETag: \"fixture\"\r\n" \
                     "x-amz-storage-class: FUTURE\r\nConnection: close\r\n\r\n")
        socket.close
      end
    end
    ENV.update("AWS_ENDPOINT_URL" => "http://127.0.0.1:#{server.addr[1]}",
               "AWS_ACCESS_KEY_ID" => "TEST", "AWS_SECRET_ACCESS_KEY" => "fixture-only")
    error = raised(Gagarchive::UnavailableError) { client.restore_status("s3://photos/a.gga") }
    assert_includes error.message, "S3::Client#head"
    refute_includes error.message, "gaga "
  ensure
    thread.kill
    server.close
  end

  def test_each_client_has_its_own_credentials
    server = start("serve-restore")
    File.write(path("config"), <<~CONFIG)
      [profile one]
      region = eu-west-1
      aws_access_key_id = ONE
      aws_secret_access_key = fixture-only
      [profile two]
      region = us-east-2
      aws_access_key_id = TWO
      aws_secret_access_key = fixture-only
    CONFIG
    ENV["AWS_CONFIG_FILE"] = path("config")
    ENV.delete("AWS_ACCESS_KEY_ID")
    ENV.delete("AWS_SECRET_ACCESS_KEY")
    clients = %w[one two].map { |profile| S3::Client.new(profile:) }
    2.times { clients.each { |item| item.head("s3://photos/online.gga") } }
    assert_equal [%w[ONE eu-west-1], %w[TWO us-east-2]] * 2,
                 server.state("trace").map { |row| row[2..3] }
    assert_equal "123456789012", clients[0].identity.account
  end

  def test_missing_configuration
    server = start("serve-restore")
    error = raised(Gagarchive::MissingRegionError) { S3::Client.new }
    assert_includes error.message, "region to S3::Client"
    ENV.delete("AWS_ACCESS_KEY_ID")
    ENV.delete("AWS_SECRET_ACCESS_KEY")
    assert_raises(Gagarchive::CredentialsError) { client.identity }
    assert_empty server.state("trace")
  end

  def test_errors_leak_no_credentials
    start("serve-restore")
    ENV["AWS_SECRET_ACCESS_KEY"] = "do-not-show"
    aws = client
    errors = [raised { aws.restore("s3://photos/denied.gga") },
              raised { App.verify(aws.open("s3://photos/lifecycle.gga")) }]
    ENV["AWS_ENDPOINT_URL"] = "http://127.0.0.1:1"
    errors << raised { client.head("s3://photos/secret-name.gga") }
    errors.each do |error|
      assert_kind_of Gagarchive::Error, error
      shown = "#{error.message} #{error.inspect} #{error.cause.inspect} #{aws.inspect}"
      refute_match(/do-not-show|secret-name|127\.0\.0\.1|X-Amz|Signature/i, shown)
    end
  end

  def test_invalid_arguments
    aws = client
    %w[photos/a.gga https://photos/a.gga s3://photos/].each do |uri|
      assert_kind_of Gagarchive::Error, raised { aws.head(uri) }
    end
    error = raised(ArgumentError) { aws.pack(tree, TARGET, storage_class: "GLACIER") }
    assert_match(/storage_class/, error.message) unless defined?(RBS::Test)
    error = raised(ArgumentError) { aws.plan_restore(TARGET, tier: :expedited) }
    assert_match(/tier/, error.message) unless defined?(RBS::Test)
    assert_raises(TypeError) { jobs.create_pack("client", path("photos"), TARGET) }
    assert_raises(ArgumentError) { aws.list_objects(TARGET, batch_size: 0) }
  end

  # Requests give up after a minute.
  def test_interrupted_requests_do_not_wait_for_the_server
    uri = "s3://photos/a.gga"
    ENV.update(serve("serve-restore").environment)
    aws = client
    ENV["AWS_ENDPOINT_URL"] = silent_server.url
    silent = client
    { identity: [], head: [uri], open: [uri], restore_status: [uri], plan_restore: [uri] }
      .each do |name, arguments|
      started = clock
      assert_raises(Timeout::Error) { Timeout.timeout(0.3) { silent.public_send(name, *arguments) } }
      assert_operator clock - started, :<, 0.8, name
    end
    # The threads that still wait do not disturb other requests.
    assert_equal 2, aws.list_objects("s3://photos/photos/").count
  end

  def test_interrupts_stop_a_transfer
    server = start("serve-upload")
    source = big
    { kill: nil, raise: RuntimeError }.each do |way, failure|
      server.call("block")
      transfer = client.pack(source, TARGET, part_bytes: PART, work_dir: @dir)
      directory = transfer.plan.job_dir
      thread = Thread.new { transfer.execute }
      thread.report_on_exception = false
      server.call("wait")
      way == :kill ? thread.kill : thread.raise(failure)
      server.call("release")
      failure ? assert_raises(failure) { thread.join(30) } : assert(thread.join(30))
      refute_path_exists directory
    end
    assert_empty server.state["objects"]
  end
end
