mod direct;
use super::*;
use crate::s3::{
    auth::{run, sdk_error},
    multipart::{self, Multipart, PartReceipt},
    transfer::index_digest,
};
use crate::{CancellationToken, Progress, local::open_input, remote::unavailable};
use aws_sdk_s3::{
    Client,
    error::ProvideErrorMetadata,
    types::{ChecksumMode, StorageClass},
};
use base64::prelude::*;
pub(super) use direct::init_pack;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Seek, SeekFrom, Write},
};

struct ObjectVersion {
    etag: String,
    version: Option<String>,
}
struct RemotePart {
    size: u64,
    digest: String,
    etag: String,
}

async fn list_parts(
    client: &Client,
    key: &S3Uri,
    upload: &str,
    token: &CancellationToken,
) -> Result<BTreeMap<i32, RemotePart>> {
    let mut parts = BTreeMap::new();
    let mut marker = 0;
    loop {
        token.check()?;
        let output = client
            .list_parts()
            .bucket(key.bucket())
            .key(key.key())
            .upload_id(upload)
            .set_part_number_marker((marker != 0).then(|| marker.to_string()))
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error().and_then(|e| e.code()) == Some("NoSuchUpload") {
                    JobFailure::MissingUpload.error()
                } else {
                    sdk_error(e)
                }
            })?;
        for part in output.parts() {
            let n = part
                .part_number()
                .filter(|n| *n > marker && *n <= 10_000)
                .ok_or_else(|| unavailable("invalid S3 part number"))?;
            let part = RemotePart {
                size: crate::s3::size(part.size())?,
                digest: part.checksum_sha256().unwrap_or_default().into(),
                etag: part.e_tag().unwrap_or_default().into(),
            };
            if parts.insert(n, part).is_some() {
                return Err(unavailable("duplicate S3 part"));
            }
        }
        match output.is_truncated() {
            Some(false) => return Ok(parts),
            Some(true) => {
                marker = output
                    .next_part_number_marker()
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&n| n > marker && n <= 10_000)
                    .ok_or_else(|| unavailable("invalid S3 part pagination"))?
            }
            None => return Err(unavailable("missing S3 part pagination status")),
        }
    }
}

fn integrity() -> Error {
    Error::new(ErrorKind::Integrity, "verify journaled upload bytes")
}
fn changed() -> Error {
    Error::new(
        ErrorKind::SourceChanged,
        "local archive changed since job creation",
    )
}
fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("remove job spool")(e)),
    }
}

impl Job {
    fn check(&self, token: &CancellationToken) -> Result<()> {
        token.check()?;
        if self.state()?.1 {
            return Err(Error::new(ErrorKind::Cancelled, "upload paused"));
        }
        Ok(())
    }

    fn metadata(&self, key: &S3Uri) -> HashMap<String, String> {
        let mut metadata = HashMap::from([
            ("gagarchive-id".into(), self.uuid.clone()),
            ("gagarchive-job".into(), self.id.clone()),
        ]);
        if key != &self.archive {
            metadata.insert("gagarchive-index-sha256".into(), self.digest.clone());
            metadata.insert(
                "gagarchive-index-key-b64".into(),
                BASE64_STANDARD.encode(self.index.key()),
            );
        }
        metadata
    }
    fn length(&self, key: &S3Uri) -> u64 {
        if key == &self.archive {
            self.size
        } else {
            self.index_size
        }
    }
    fn storage(&self, key: &S3Uri) -> ArchiveClass {
        if key == &self.archive {
            self.class
        } else {
            ArchiveClass::Standard
        }
    }

    // Completion may have committed even when the worker never received
    // its response. Never accept an object based on name or UUID alone.
    fn published(&self, client: &Client, key: &S3Uri) -> Result<Option<ObjectVersion>> {
        let head = run(async {
            match client
                .head_object()
                .bucket(key.bucket())
                .key(key.key())
                .checksum_mode(ChecksumMode::Enabled)
                .send()
                .await
            {
                Ok(output) => Ok(Some(output)),
                Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) => Ok(None),
                Err(e) => Err(sdk_error(e)),
            }
        })?;
        let Some(head) = head else { return Ok(None) };
        if !self
            .metadata(key)
            .iter()
            .all(|(k, v)| head.metadata().and_then(|m| m.get(k)) == Some(v))
        {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "S3 object belongs to another job",
            ));
        }
        let mut stmt = self
            .db
            .prepare(
                "SELECT sha,length FROM parts WHERE key=? AND etag IS NOT NULL ORDER BY number",
            )
            .map_err(sql)?;
        let mut rows = stmt.query([key.key()]).map_err(sql)?;
        let mut composite = Sha256::new();
        let mut count = 0;
        let mut length = 0u64;
        while let Some(row) = rows.next().map_err(sql)? {
            composite.update(row.get::<_, [u8; 32]>(0).map_err(sql)?);
            length = length
                .checked_add(row.get(1).map_err(sql)?)
                .ok_or_else(integrity)?;
            count += 1;
        }
        let hash = format!("{}-{count}", BASE64_STANDARD.encode(composite.finalize()));
        if length != self.length(key)
            || crate::s3::size(head.content_length)? != length
            || head.checksum_sha256() != Some(&hash)
            || head
                .storage_class()
                .map_or("STANDARD", StorageClass::as_str)
                != self.storage(key).as_str()
        {
            return Err(integrity());
        }
        Ok(Some(ObjectVersion {
            etag: head.e_tag.ok_or_else(integrity)?,
            version: head.version_id,
        }))
    }

    fn clear_stage(&self, client: &Client) -> Result<()> {
        if let Some(obj) = self.published(client, &self.stage)? {
            crate::s3::delete_stage(client, &self.stage, obj.etag, obj.version)?;
        }
        Ok(())
    }

    fn copy_part(
        &self,
        key: &S3Uri,
        start: u64,
        len: u64,
        token: &CancellationToken,
    ) -> Result<[u8; 32]> {
        let archive = key == &self.archive;
        let mut input = if archive {
            open_input(&self.source)?
        } else {
            open_input(&self.dir.join("index.stage"))?
        };
        let check = |f: &File| -> Result<()> {
            if archive
                && identity(&f.metadata().map_err(io_error("check archive identity"))?)
                    != self.identity
            {
                return Err(changed());
            }
            Ok(())
        };
        check(&input)?;
        input
            .seek(SeekFrom::Start(start))
            .map_err(io_error("seek to part boundary"))?;
        let mut spool =
            File::create(self.dir.join("part")).map_err(io_error("create durable part"))?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 256 << 10];
        let mut left = len;
        while left > 0 {
            token.check()?;
            let n = left.min(buf.len() as u64) as usize;
            input.read_exact(&mut buf[..n]).map_err(|e| {
                if archive && e.kind() == std::io::ErrorKind::UnexpectedEof {
                    changed()
                } else {
                    io_error("read part input")(e)
                }
            })?;
            hash.update(&buf[..n]);
            spool
                .write_all(&buf[..n])
                .map_err(io_error("spool durable part"))?;
            left -= n as u64;
        }
        check(&input)?;
        spool.sync_all().map_err(io_error("sync durable part"))?;
        sync_dir(&self.dir)?;
        Ok(hash.finalize().into())
    }

    fn acknowledge(
        &self,
        upload: &Multipart<'_>,
        key: &S3Uri,
        number: i32,
        len: u64,
        digest: [u8; 32],
    ) -> Result<String> {
        let spool = self.dir.join("part");
        let etag = upload.send_part(&spool, number, len, digest)?;
        let updated = self
            .db
            .execute(
                "UPDATE parts SET etag=? WHERE key=? AND number=? AND etag IS NULL",
                params![etag, key.key(), number],
            )
            .map_err(sql)?;
        if updated != 1 {
            return Err(integrity());
        }
        remove_file(&spool)?;
        Ok(etag)
    }

    // Reclaim the single spool slot before regenerating any missing
    // earlier part. Receipt order for CompleteMultipartUpload stays sorted.
    fn replay_pending(
        &self,
        client: &Client,
        token: &CancellationToken,
        current: &S3Uri,
        remote: &mut BTreeMap<i32, RemotePart>,
        stats: &mut ResumeReport,
    ) -> Result<Option<i32>> {
        let mut stmt = self
            .db
            .prepare("SELECT key,number,start,length,sha FROM parts WHERE etag IS NULL")
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let Some(row) = rows.next().map_err(sql)? else {
            return Ok(None);
        };
        let key_name: String = row.get(0).map_err(sql)?;
        let key = [&self.archive, &self.index, &self.stage]
            .into_iter()
            .find(|k| k.key() == key_name)
            .ok_or_else(integrity)?;
        let number: i32 = row.get(1).map_err(sql)?;
        let start: u64 = row.get(2).map_err(sql)?;
        let len: u64 = row.get(3).map_err(sql)?;
        let sha: [u8; 32] = row.get(4).map_err(sql)?;
        if rows.next().map_err(sql)?.is_some()
            || !(1..=10000).contains(&number)
            || start != (number as u64 - 1) * self.part_bytes
            || start >= self.length(key)
            || len != (self.length(key) - start).min(self.part_bytes)
        {
            return Err(integrity());
        }
        drop(rows);
        drop(stmt);
        let mut file = open_input(&self.dir.join("part"))?;
        if file
            .metadata()
            .map_err(io_error("inspect pending part"))?
            .len()
            != len
            || index_digest(&mut file, token, None)? != hex::encode(sha)
        {
            return Err(integrity());
        }
        drop(file);
        let id: String = self
            .db
            .query_row(
                "SELECT upload_id FROM uploads WHERE key=?",
                [key.key()],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if key != current {
            run(list_parts(client, key, &id, token))?;
        }
        let mut upload = Multipart::new(
            client,
            key,
            token,
            &self.dir,
            self.part_bytes,
            StorageClass::from(self.storage(key).as_str()),
            self.metadata(key),
        );
        upload.attach(id);
        self.check(token)?;
        let etag = self.acknowledge(&upload, key, number, len, sha)?;
        stats.sent_bytes += len;
        if key == current {
            remote.insert(
                number,
                RemotePart {
                    size: len,
                    digest: BASE64_STANDARD.encode(sha),
                    etag,
                },
            );
            Ok(Some(number))
        } else {
            Ok(None)
        }
    }

    fn prepare_parts<'a>(
        &'a self,
        client: &'a Client,
        key: &'a S3Uri,
        token: &'a CancellationToken,
        ctx: &mut OperationContext<'_>,
        stats: &mut ResumeReport,
        stage_checksum: Option<String>,
    ) -> Result<Multipart<'a>> {
        self.check(token)?;
        let saved: Option<String> = self
            .db
            .query_row(
                "SELECT upload_id FROM uploads WHERE key=?",
                [key.key()],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        let mut metadata = self.metadata(key);
        // An existing MPU may have been initiated before this field was added.
        if saved.is_none()
            && let Some(checksum) = stage_checksum
        {
            metadata.insert(crate::s3::ARCHIVE_CHECKSUM.into(), checksum);
        }
        let mut upload = Multipart::new(
            client,
            key,
            token,
            &self.dir,
            self.part_bytes,
            StorageClass::from(self.storage(key).as_str()),
            metadata,
        );
        let mut remote = if let Some(id) = saved {
            let parts = run(list_parts(client, key, &id, token))?;
            upload.attach(id);
            parts
        } else {
            let id = upload.initiate()?.to_owned();
            self.db
                .execute("INSERT INTO uploads VALUES(?,?)", params![key.key(), id])
                .map_err(sql)?;
            upload.attach(id);
            BTreeMap::new()
        };
        let replayed = self.replay_pending(client, token, key, &mut remote, stats)?;
        let streaming = self.direct_pack && key == &self.archive;
        let size = if streaming && self.state()?.0 == JobPhase::Writing {
            // The next part is still local. Reconcile only the sealed prefix.
            let end: u64 = self
                .db
                .query_row("SELECT durable FROM packing", [], |r| r.get(0))
                .map_err(sql)?;
            if end > self.size {
                return Err(integrity());
            }
            end - end % self.part_bytes
        } else {
            self.length(key)
        };
        let spool = self.dir.join("part");
        for number in 1..=size.div_ceil(self.part_bytes) as i32 {
            self.check(token)?;
            let start = (number as u64 - 1) * self.part_bytes;
            let len = (size - start).min(self.part_bytes);
            let saved: Option<([u8; 32], Option<String>)> = self
                .db
                .query_row(
                    "SELECT sha,etag FROM parts WHERE key=? AND number=? AND start=? AND length=?",
                    params![key.key(), number, start, len],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            let confirmed = saved.as_ref().and_then(|(sha, etag)| {
                let etag = etag.as_ref()?;
                let stored = remote.get(&number)?;
                (stored.etag == *etag
                    && stored.size == len
                    && stored.digest == BASE64_STANDARD.encode(sha))
                .then(|| (*sha, etag.clone()))
            });
            let (sha256, etag) = if let Some(pair) = confirmed {
                if replayed != Some(number) {
                    stats.reused_bytes += len;
                }
                pair
            } else {
                if streaming {
                    // Completed inputs may have disappeared. Never overwrite
                    // an unrelated receipt or combine two versions of a file.
                    return Err(Error::new(
                        ErrorKind::Integrity,
                        "a confirmed direct upload part is missing or changed",
                    ));
                }
                // Until the SQLite insert succeeds no durable record needs
                // this file. Release even a partially written spool on error.
                let guard = tempfile::TempPath::try_from_path(&spool)
                    .map_err(io_error("track part spool"))?;
                let digest = self.copy_part(key, start, len, token)?;
                if key == &self.archive {
                    stats.source_bytes_read += len;
                }
                if saved.is_some_and(|(old, _)| old != digest) {
                    return Err(integrity());
                }
                self.db
                    .execute(
                        "INSERT OR REPLACE INTO parts VALUES(?,?,?,?,?,NULL)",
                        params![key.key(), number, start, len, digest],
                    )
                    .map_err(sql)?;
                let _ = guard
                    .keep()
                    .map_err(|e| io_error("retain pending part")(e.error))?;
                self.check(token)?;
                let etag = self.acknowledge(&upload, key, number, len, digest)?;
                stats.sent_bytes += len;
                (digest, etag)
            };
            upload.record(PartReceipt {
                number,
                range: start..start + len,
                sha256,
                etag,
            })?;
            if key == &self.archive && !streaming {
                ctx.report(Progress {
                    input_bytes: start + len,
                    output_bytes: start + len,
                    completed_entries: 0,
                })?;
            }
        }
        self.check(token)?;
        Ok(upload)
    }

    fn publish_index(
        &self,
        client: &Client,
        stage_checksum: Option<String>,
        ctx: &mut OperationContext<'_>,
        stats: &mut ResumeReport,
    ) -> Result<()> {
        let key = if stage_checksum.is_some() {
            &self.stage
        } else {
            &self.index
        };
        if self.published(client, key)?.is_some() {
            return Ok(());
        }
        let token = ctx.cancellation.clone();
        let mut index = open_input(&self.dir.join("index.stage"))?;
        if index_digest(&mut index, &token, None)? != self.digest {
            return Err(integrity());
        }
        self.prepare_parts(client, key, &token, ctx, stats, stage_checksum)?
            .complete(self.index_size)?;
        Ok(())
    }

    pub(super) fn run(
        &mut self,
        client: &S3Client,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ResumeReport> {
        let mut stats = ResumeReport::default();
        let (phase, _) = self.state()?;
        match phase {
            JobPhase::Completed => return Ok(stats),
            JobPhase::Cancelled => return Err(JobFailure::Cancelled.error()),
            _ => {}
        }
        ctx.cancellation.check()?;
        self.db.execute("UPDATE job SET pause=0", []).map_err(sql)?;
        let s3 = &client.s3;
        let token = ctx.cancellation.clone();
        self.check(&token)?;
        if self.published(s3, &self.archive)?.is_none() {
            if matches!(phase, JobPhase::Publishing | JobPhase::Cleanup) {
                return Err(integrity());
            }
            multipart::check_free(s3, &self.index)?;
            let streamed = self.direct_pack && phase == JobPhase::Writing;
            if streamed {
                let (info, digest) = self.stream_archive(s3, &token, ctx, &mut stats)?;
                self.size = info.archive_size;
                self.index_size = info.index_size;
                self.digest = digest;
            }
            // Reconcile the sealed manifest, including a possible final
            // short part. Never count bytes sent in this invocation as reused.
            let reused = stats.reused_bytes;
            let archive = self.prepare_parts(s3, &self.archive, &token, ctx, &mut stats, None)?;
            if streamed {
                stats.reused_bytes = reused;
            }
            // Once completion was attempted, even a failed HEAD on a
            // subsequent run must never re-enable destructive cancellation.
            if phase != JobPhase::Completing {
                self.advance(JobPhase::Staging)?;
            }
            self.publish_index(s3, Some(archive.checksum()), ctx, &mut stats)?;
            self.check(&token)?;
            self.advance(JobPhase::Completing)?;
            if let Err(e) = archive.complete(self.size) {
                // A definitive precondition failure plus a foreign object
                // permits discarding this MPU. Preserve an earlier ambiguous
                // attempt even if a later retry finds a different object.
                if phase != JobPhase::Completing
                    && e.kind() == ErrorKind::AlreadyExists
                    && self
                        .published(s3, &self.archive)
                        .is_err_and(|other| other.kind() == ErrorKind::AlreadyExists)
                {
                    self.advance(JobPhase::Staging)?;
                }
                return Err(e);
            }
        }
        self.check(&token)?;
        if phase != JobPhase::Cleanup {
            self.advance(JobPhase::Publishing)?;
        }
        self.publish_index(s3, None, ctx, &mut stats)?;
        self.advance(JobPhase::Cleanup)?;
        self.clear_stage(s3)?;
        self.finish(JobPhase::Completed)?;
        Ok(stats)
    }

    fn finish(&self, phase: JobPhase) -> Result<()> {
        remove_file(&self.dir.join("part"))?;
        remove_file(&self.dir.join("index.stage"))?;
        if self.direct_pack {
            remove_file(&self.dir.join("inventory.sqlite"))?;
            self.db
                .execute_batch("DROP TABLE IF EXISTS done;")
                .map_err(sql)?;
        }
        self.advance(phase)?;
        Ok(())
    }

    pub(super) fn discard(&self, client: &S3Client) -> Result<()> {
        match self.state()?.0 {
            JobPhase::Cancelled | JobPhase::Completed => return Ok(()),
            JobPhase::Completing | JobPhase::Publishing | JobPhase::Cleanup => {
                return Err(JobFailure::Published.error());
            }
            _ => {}
        }
        let mut stmt = self
            .db
            .prepare("SELECT key,upload_id FROM uploads")
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let key: String = row.get(0).map_err(sql)?;
            let upload: String = row.get(1).map_err(sql)?;
            run(async {
                match client
                    .s3
                    .abort_multipart_upload()
                    .bucket(self.archive.bucket())
                    .key(&key)
                    .upload_id(upload)
                    .send()
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(e)
                        if e.as_service_error().and_then(|e| e.code()) == Some("NoSuchUpload") =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(sdk_error(e)),
                }
            })?;
        }
        self.clear_stage(&client.s3)?;
        self.finish(JobPhase::Cancelled)
    }
}
