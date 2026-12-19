# frozen_string_literal: true

require_relative "../gagarchive"

module Gagarchive
  unless Native::S3
    raise LoadError.new(Backend.s3_error&.message || "S3 support is missing"),
          cause: Backend.s3_error
  end

  # Optional Amazon S3 operations and resumable uploads.
  #
  # Loading this file neither reads AWS settings nor opens connections. All
  # requests of a process share native threads that a child process does not
  # have. In a server that forks, create clients after the fork.
  module S3
    Identity = Data.define(:account, :arn)
    # Fields of HeadObject. Object metadata alone cannot verify a pairing.
    ObjectMetadata = Data.define(:size, :version_id, :etag, :storage_class, :restore,
                                 :archive_status, :archive_id, :index_sha256)
    ObjectSummary = Data.define(:uri, :key, :size, :storage_class)

    # `state` is :online, :cold, :restoring, :restored or :expired.
    RestoreStatus = Data.define(:object, :state, :available, :expires_at) do
      def self.build(object, *rest) # :nodoc:
        new(ObjectMetadata.new(*object), *rest)
      end
    end

    # Status just before the decision and what was or would be requested.
    # `action` is :would_request, :accepted, :already_in_progress or
    # :already_available.
    RestorePlan = Data.define(:before, :tier, :days, :action, :restore_bytes) do
      def self.build(before, *rest) # :nodoc:
        new(RestoreStatus.build(*before), *rest)
      end
    end

    RecoveryReport = Data.define(:archive, :index, :archive_id, :index_size, :already_published)
    TransferPlan = Data.define(:archive, :index, :stage, :archive_id, :storage_class,
                               :max_archive_bytes, :max_index_bytes, :part_bytes,
                               :scratch_bytes, :job_dir)
    TransferReport = Data.define(:archive, :index_sha256, :parts, :peak_part_bytes)
    # `archive_bytes` is an upper bound while `archive_bytes_estimated` is true.
    UploadJobStatus = Data.define(:id, :phase, :running, :pause_requested, :confirmed_bytes,
                                  :archive_bytes, :archive_bytes_estimated, :direct_pack,
                                  :profile, :region)
    # Bytes handled by one call of `resume`, excluding retries of the SDK.
    ResumeReport = Data.define(:sent_bytes, :reused_bytes, :source_bytes_read)

    # One AWS configuration with its own credential cache.
    class Client
      # Resolve the profile, region and credentials through the standard chain.
      def initialize(profile: nil, region: nil)
        @native = run(Native::Client.connect(profile, region))
      end

      # :nodoc:
      def self.native(client)
        raise TypeError, "expected an S3::Client" unless client.is_a?(self)

        client.instance_variable_get(:@native)
      end

      def identity
        Identity.new(*run(@native.identity))
      end

      def head(uri)
        ObjectMetadata.new(*run(@native.head(uri)))
      end

      # Yield an ObjectSummary for each object below a prefix. Without a block,
      # return an Enumerator.
      def list_objects(prefix, batch_size: 1000, cancel: nil, &block)
        raise ArgumentError, "batch_size must be positive" unless batch_size.positive?

        list = lambda do |consumer|
          Operations.list(@native.list_objects(prefix, batch_size, cancel), cancel) do |object|
            consumer.call(ObjectSummary.new(*object))
          end
        end
        return Enumerator.new { |yielder| list.call(yielder.to_proc) } unless block

        list.call(block)
        nil
      end

      # Pin one object version, and optionally its detached index, as a source
      # for the Application API.
      def open(uri, version_id: nil, index_uri: nil, cancel: nil)
        run(@native.open(uri, version_id, index_uri, cancel))
      end

      # Plan to pack a directory straight to S3. Nothing is sent before
      # Transfer#execute. With a block, close the transfer afterwards.
      def pack(source, destination, compression: :auto, storage_class: "DEEP_ARCHIVE",
               part_bytes: nil, work_dir: nil, max_inventory_bytes: nil, limits: nil,
               cancel: nil, &)
        options = [source, destination, compression, storage_class, part_bytes,
                   max_inventory_bytes, limits]
        Transfer.use(run(@native.pack(options, work_dir, cancel)), &)
      end

      # Plan to upload an existing archive. Like `pack`, this only prepares it.
      def upload(archive, destination, storage_class: "DEEP_ARCHIVE", part_bytes: nil,
                 work_dir: nil, limits: nil, cancel: nil, &)
        options = [archive, destination, storage_class, part_bytes, limits]
        Transfer.use(run(@native.upload(options, work_dir, cancel)), &)
      end

      def restore_status(uri, version_id: nil)
        RestoreStatus.build(*run(@native.restore_status(uri, version_id)))
      end

      # Read the status and tell what `restore` would do. `tier` is :bulk or
      # :standard.
      def plan_restore(uri, version_id: nil, tier: :bulk, days: 1)
        RestorePlan.build(*run(@native.plan_restore(uri, version_id, tier, days)))
      end

      # Request a temporary copy. This can incur AWS charges.
      def restore(uri, version_id: nil, tier: :bulk, days: 1, cancel: nil)
        RestorePlan.build(*run(@native.restore(uri, version_id, tier, days, cancel)))
      end

      # Publish the index of an archive whose upload stopped just before that.
      def recover_index(stage_uri, part_bytes: nil, work_dir: nil, limits: nil, cancel: nil, &)
        task = @native.recover_index(stage_uri, part_bytes, work_dir, limits, cancel)
        RecoveryReport.new(*run(task, &))
      end

      private

      def run(task, &)
        Operations.run(task, [], [], &)
      end
    end

    # A prepared one-shot transfer. Closing it removes unused scratch files.
    class Transfer
      # :nodoc:
      def self.use(native)
        transfer = new(native)
        return transfer unless block_given?

        begin
          yield transfer
        ensure
          transfer.close
        end
      end

      def initialize(native) # :nodoc:
        @native = native
      end

      def plan
        TransferPlan.new(*@native.plan)
      end

      # Send everything and return a TransferReport. This works once.
      def execute(cancel: nil, &)
        archive, *rest = Operations.run(@native.execute(cancel), [], [], &)
        TransferReport.new(App::PackReport.new(*archive), *rest)
      end

      def close
        @native.close
        nil
      end

      def closed?
        @native.closed?
      end
    end

    # Durable uploads in a private directory outside the input. The command
    # `gaga` can use the same directory.
    class UploadJobs
      def initialize(root)
        @native = Native::UploadJobs.new(root)
      end

      # Plan to pack a directory straight to S3. The journal stores the profile
      # and region of the client, but no credentials.
      def create_pack(client, source, destination, compression: :auto,
                      storage_class: "DEEP_ARCHIVE", part_bytes: nil, max_inventory_bytes: nil,
                      limits: nil, cancel: nil)
        options = [source, destination, compression, storage_class, part_bytes,
                   max_inventory_bytes, limits]
        create(@native.create_pack(Client.native(client), options, cancel))
      end

      # Plan to upload an existing archive.
      def create_upload(client, archive, destination, storage_class: "DEEP_ARCHIVE",
                        part_bytes: nil, limits: nil, cancel: nil)
        options = [archive, destination, storage_class, part_bytes, limits]
        create(@native.create_upload(Client.native(client), options, cancel))
      end

      # Find a job, for example one of an earlier process.
      def open(id)
        job = UploadJob.new(@native, id)
        job.status
        job
      end

      # Return an UploadJobStatus for each job.
      def list
        @native.list.map { |status| UploadJobStatus.new(*status) }
      end

      private

      def create(task)
        UploadJob.new(@native, Operations.run(task, [], []))
      end
    end

    # One upload. It lives on disk and does not depend on this object.
    class UploadJob
      attr_reader :id

      def initialize(native, id) # :nodoc:
        @native = native
        @id = id
      end

      def status
        UploadJobStatus.new(*@native.status(@id))
      end

      # Ask the worker to stop. The job can be resumed.
      def pause
        @native.pause(@id)
        nil
      end

      # Start or continue the job and wait for it. Confirmed parts are not sent
      # again. Return a ResumeReport.
      def resume(client, cancel: nil, &)
        task = @native.resume(@id, Client.native(client), cancel)
        ResumeReport.new(*Operations.run(task, [], [], &))
      end

      # Abort the upload and discard the job.
      def cancel(client)
        Operations.run(@native.cancel(@id, Client.native(client)), [], [])
        nil
      end
    end
  end
end
