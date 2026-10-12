//! Rotating Avro writer shared by the exchange websocket writers.
//!
//! Each market gets one file per UTC-aligned `SEGMENT_SECONDS` window. Rows are
//! routed by their exchange timestamp, and a window's file stays open for a
//! grace period (`SEGMENT_GRACE_SECONDS`, default 10s) after the window ends, so
//! events stamped just before a boundary that arrive just after it still reach
//! their window's file instead of starting a second one.
use crate::avro_files::{finalize_avro_file, live_segment_end_for, live_segment_start_for};
use crate::background_avro_writer::{BackgroundAvroWriter, BackgroundAvroWriterBackend};
use anyhow::{Context, Result};
use apache_avro::{Codec, Schema, Writer, types::Value};
use chrono::{Datelike, TimeZone, Utc};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::BufWriter,
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_GRACE: Duration = Duration::from_secs(10);

/// How long a window's file stays open after the window ends, from
/// `SEGMENT_GRACE_SECONDS` (default 10).
pub(crate) fn segment_grace_from_env() -> Result<Duration> {
    match env::var("SEGMENT_GRACE_SECONDS") {
        Ok(value) => Ok(Duration::from_secs(
            value
                .trim()
                .parse()
                .context("invalid SEGMENT_GRACE_SECONDS")?,
        )),
        Err(_) => Ok(DEFAULT_GRACE),
    }
}

/// Where one market's files go and what they are tagged with.
pub(crate) struct WindowFileSpec {
    /// Writer name for errors and the thread name, for example
    /// `Binance Avro writer`.
    pub label: &'static str,
    /// Directory holding `<key>/YYYY/MM/DD/<window_start_ns>.avro`.
    pub dir: PathBuf,
    /// Market directory name, for example the symbol.
    pub key: String,
    /// Avro user metadata; `window_start_ns` and `window_end_ns` are appended.
    pub metadata: Vec<(&'static str, String)>,
}

struct OpenWindowFile {
    start_ns: i64,
    end_ns: i64,
    path: PathBuf,
    writer: Writer<'static, BufWriter<File>>,
}

pub(crate) struct WindowAvroWriter {
    schema: &'static Schema,
    codec: Codec,
    spec: WindowFileSpec,
    capture_start_ns: i64,
    segment_duration_ns: Option<i64>,
    grace_ns: i64,
    /// Open files in window order: normally one, two around a boundary.
    open: Vec<OpenWindowFile>,
    /// End of the newest finalized window; rows for windows ending at or
    /// before it can no longer get their own file.
    finalized_end_ns: i64,
    late_rows: u64,
}

impl WindowAvroWriter {
    pub(crate) fn new(
        schema: &'static Schema,
        codec: Codec,
        spec: WindowFileSpec,
        capture_start_ns: i64,
        segment_duration: Option<Duration>,
        grace: Duration,
    ) -> Self {
        let nanos = |duration: Duration| duration.as_nanos().min(i64::MAX as u128) as i64;
        Self {
            schema,
            codec,
            spec,
            capture_start_ns,
            segment_duration_ns: segment_duration.map(nanos),
            grace_ns: nanos(grace),
            open: Vec::new(),
            finalized_end_ns: i64::MIN,
            late_rows: 0,
        }
    }

    /// Spawn the writer on its own thread, with the grace from the environment.
    pub(crate) fn spawn(
        schema: &'static Schema,
        codec: Codec,
        spec: WindowFileSpec,
        capture_start_ns: i64,
        segment_duration: Option<Duration>,
    ) -> Result<BackgroundAvroWriter<Self>> {
        let label = spec.label;
        let thread_name = label.to_ascii_lowercase().replace(' ', "-");
        let grace = segment_grace_from_env()?;
        let writer = Self::new(
            schema,
            codec,
            spec,
            capture_start_ns,
            segment_duration,
            grace,
        );
        BackgroundAvroWriter::spawn(label, thread_name, writer)
    }

    fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        let mut start_ns = live_segment_start_for(
            timestamp_ns,
            self.capture_start_ns,
            self.segment_duration_ns,
        );
        if live_segment_end_for(start_ns, self.segment_duration_ns) <= self.finalized_end_ns {
            // Later than the grace period: keep the row, in the oldest open
            // window, rather than create a second file for a finished window.
            let next_ns = self.finalized_end_ns;
            start_ns = self.open.first().map_or(next_ns, |file| file.start_ns);
            self.late_rows += 1;
            if self.late_rows.is_power_of_two() {
                eprintln!(
                    "{} {}: {} row(s) arrived after their window was finalized; latest stamped \
                     {timestamp_ns} written to window {start_ns}",
                    self.spec.label, self.spec.key, self.late_rows
                );
            }
        }
        let index = match self.open.iter().position(|file| file.start_ns == start_ns) {
            Some(index) => index,
            None => {
                let file = self.open_file(start_ns)?;
                let index = self.open.partition_point(|open| open.start_ns < start_ns);
                self.open.insert(index, file);
                index
            }
        };
        self.open[index]
            .writer
            .append(value)
            .with_context(|| format!("{}: failed to append row", self.spec.label))?;
        Ok(())
    }

    /// Finalize every file whose window ended at least the grace period ago.
    fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        while self
            .open
            .first()
            .is_some_and(|file| now_ns >= file.end_ns.saturating_add(self.grace_ns))
        {
            let file = self.open.remove(0);
            self.finalize(file)?;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        for file in std::mem::take(&mut self.open) {
            self.finalize(file)?;
        }
        Ok(())
    }

    fn finalize(&mut self, mut file: OpenWindowFile) -> Result<()> {
        file.writer
            .flush()
            .with_context(|| format!("{}: failed to flush", self.spec.label))?;
        drop(file.writer);
        finalize_avro_file(&file.path, file.start_ns, &["timestampNs"])?;
        self.finalized_end_ns = self.finalized_end_ns.max(file.end_ns);
        Ok(())
    }

    fn open_file(&self, start_ns: i64) -> Result<OpenWindowFile> {
        let end_ns = live_segment_end_for(start_ns, self.segment_duration_ns);
        let path = dated_dir(&self.spec.dir.join(&self.spec.key), start_ns)
            .join(format!("{start_ns}.avro"));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        let mut writer = Writer::builder()
            .schema(self.schema)
            .writer(BufWriter::new(file))
            .codec(self.codec)
            .marker(rand::random())
            .build();
        let window = [
            ("window_start_ns", start_ns.to_string()),
            ("window_end_ns", end_ns.to_string()),
        ];
        for (key, value) in self.spec.metadata.iter().cloned().chain(window) {
            writer
                .add_user_metadata(key.to_string(), value)
                .with_context(|| {
                    format!("{}: failed to add Avro metadata {key}", self.spec.label)
                })?;
        }
        Ok(OpenWindowFile {
            start_ns,
            end_ns,
            path,
            writer,
        })
    }
}

fn dated_dir(base: &Path, timestamp_ns: i64) -> PathBuf {
    let date = Utc.timestamp_nanos(timestamp_ns);
    base.join(format!("{:04}", date.year()))
        .join(format!("{:02}", date.month()))
        .join(format!("{:02}", date.day()))
}

impl BackgroundAvroWriterBackend for WindowAvroWriter {
    type FileState = ();

    fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        WindowAvroWriter::append(self, timestamp_ns, value)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        WindowAvroWriter::close(self)
    }

    fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        WindowAvroWriter::close_expired(self, now_ns)
    }

    fn current_file_state(&self) -> Option<Self::FileState> {
        None
    }
}

#[cfg(test)]
#[path = "window_writer_tests.rs"]
mod tests;
