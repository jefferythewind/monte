use super::*;
use crate::background_avro_writer::{BackgroundAvroWriter, BackgroundAvroWriterBackend};

#[derive(Clone, Copy)]
pub(super) enum DatasetKind {
    OrderEvent,
    OrderBookSnapshot,
}

impl DatasetKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::OrderEvent => "order_events",
            Self::OrderBookSnapshot => "orderbook_snapshots",
        }
    }

    fn timestamp_fields(self) -> &'static [&'static str] {
        match self {
            Self::OrderEvent => &["timestampNs"],
            Self::OrderBookSnapshot => &["snapshotTimestampNs"],
        }
    }
}

pub(super) struct RotatingAvroWriter {
    mode: RotatingAvroWriterMode,
}

enum RotatingAvroWriterMode {
    #[allow(dead_code)]
    Direct(RotatingAvroWriterInner),
    Background(BackgroundAvroWriter<RotatingAvroWriterInner>),
}

pub(super) struct RotatingAvroWriterInner {
    dataset_kind: DatasetKind,
    schema: &'static Schema,
    codec: Codec,
    data_dir: PathBuf,
    market: MarketConfig,
    trading_address: Address20,
    segment_duration_ns: Option<i64>,
    current: Option<OpenAvroFile>,
    last_appendable_file: Option<PersistedOpenFile>,
    known_markers: HashMap<i64, [u8; 16]>,
}

struct OpenAvroFile {
    window_start_ns: i64,
    marker: [u8; 16],
    path: PathBuf,
    writer: Writer<'static, BufWriter<File>>,
}

impl RotatingAvroWriter {
    #[allow(dead_code)]
    pub(super) fn new(
        dataset_kind: DatasetKind,
        schema: &'static Schema,
        codec: Codec,
        data_dir: PathBuf,
        market: &MarketConfig,
        trading_address: Address20,
        segment_duration: Option<Duration>,
        resume_state: Option<PersistedOpenFile>,
    ) -> Self {
        Self {
            mode: RotatingAvroWriterMode::Direct(RotatingAvroWriterInner::new(
                dataset_kind,
                schema,
                codec,
                data_dir,
                market,
                trading_address,
                segment_duration,
                resume_state,
            )),
        }
    }

    pub(super) fn new_background(
        dataset_kind: DatasetKind,
        schema: &'static Schema,
        codec: Codec,
        data_dir: PathBuf,
        market: &MarketConfig,
        trading_address: Address20,
        segment_duration: Option<Duration>,
        resume_state: Option<PersistedOpenFile>,
    ) -> Result<Self> {
        Ok(Self {
            mode: RotatingAvroWriterMode::Background(BackgroundAvroWriter::spawn(
                "Drake Avro writer",
                "drake-avro-writer",
                RotatingAvroWriterInner::new(
                    dataset_kind,
                    schema,
                    codec,
                    data_dir,
                    market,
                    trading_address,
                    segment_duration,
                    resume_state,
                ),
            )?),
        })
    }

    pub(super) fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        match &mut self.mode {
            RotatingAvroWriterMode::Direct(writer) => writer.append(timestamp_ns, value),
            RotatingAvroWriterMode::Background(writer) => writer.append(timestamp_ns, value),
        }
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        match &mut self.mode {
            RotatingAvroWriterMode::Direct(writer) => writer.flush(),
            RotatingAvroWriterMode::Background(writer) => writer.flush(),
        }
    }

    pub(super) fn close(&mut self) -> Result<()> {
        match &mut self.mode {
            RotatingAvroWriterMode::Direct(writer) => writer.close(),
            RotatingAvroWriterMode::Background(writer) => writer.close(),
        }
    }

    pub(super) fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        match &mut self.mode {
            RotatingAvroWriterMode::Direct(writer) => writer.close_expired(now_ns),
            RotatingAvroWriterMode::Background(writer) => writer.close_expired(now_ns),
        }
    }

    pub(super) fn current_file_state(&mut self) -> Result<Option<PersistedOpenFile>> {
        match &mut self.mode {
            RotatingAvroWriterMode::Direct(writer) => Ok(writer.current_file_state()),
            RotatingAvroWriterMode::Background(writer) => writer.current_file_state(),
        }
    }
}

impl BackgroundAvroWriterBackend for RotatingAvroWriterInner {
    type FileState = PersistedOpenFile;

    fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        RotatingAvroWriterInner::append(self, timestamp_ns, value)
    }

    fn flush(&mut self) -> Result<()> {
        RotatingAvroWriterInner::flush(self)
    }

    fn close(&mut self) -> Result<()> {
        RotatingAvroWriterInner::close(self)
    }

    fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        RotatingAvroWriterInner::close_expired(self, now_ns)
    }

    fn current_file_state(&self) -> Option<Self::FileState> {
        RotatingAvroWriterInner::current_file_state(self)
    }
}

impl RotatingAvroWriterInner {
    fn new(
        dataset_kind: DatasetKind,
        schema: &'static Schema,
        codec: Codec,
        data_dir: PathBuf,
        market: &MarketConfig,
        trading_address: Address20,
        segment_duration: Option<Duration>,
        resume_state: Option<PersistedOpenFile>,
    ) -> Self {
        let mut known_markers = HashMap::new();
        if let Some(resume) = &resume_state {
            if let Ok(marker) = parse_hex_bytes::<16>(&resume.marker_hex) {
                known_markers.insert(resume.window_start_ns, marker);
            }
        }
        let segment_duration_ns =
            segment_duration.map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64);
        Self {
            dataset_kind,
            schema,
            codec,
            data_dir,
            market: market.clone(),
            trading_address,
            segment_duration_ns,
            current: None,
            last_appendable_file: resume_state,
            known_markers,
        }
    }

    fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        let window_start_ns = self.segment_start_for(timestamp_ns);
        self.ensure_open(window_start_ns)?;
        self.current
            .as_mut()
            .expect("writer opened")
            .writer
            .append(value)
            .context("failed to append Drake Avro value")?;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(current) = self.current.as_mut() {
            current
                .writer
                .flush()
                .context("failed to flush Drake Avro writer")?;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        self.close_current()
    }

    fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        if self
            .current
            .as_ref()
            .map(|current| now_ns >= self.segment_end_for(current.window_start_ns))
            .unwrap_or(false)
        {
            self.close_current()?;
        }
        Ok(())
    }

    fn current_file_state(&self) -> Option<PersistedOpenFile> {
        self.current
            .as_ref()
            .map(|current| PersistedOpenFile {
                window_start_ns: current.window_start_ns,
                marker_hex: hex::encode(current.marker),
            })
            .or_else(|| self.last_appendable_file.clone())
    }

    fn ensure_open(&mut self, window_start_ns: i64) -> Result<()> {
        if self
            .current
            .as_ref()
            .map(|current| current.window_start_ns == window_start_ns)
            .unwrap_or(false)
        {
            return Ok(());
        }
        self.close_current()?;
        self.current = Some(self.open_file(window_start_ns)?);
        Ok(())
    }

    fn close_current(&mut self) -> Result<()> {
        let Some(mut current) = self.current.take() else {
            return Ok(());
        };
        current
            .writer
            .flush()
            .context("failed to flush Drake Avro writer")?;
        drop(current.writer);
        finalize_avro_file(
            &current.path,
            current.window_start_ns,
            self.dataset_kind.timestamp_fields(),
        )?;
        self.last_appendable_file = Some(PersistedOpenFile {
            window_start_ns: current.window_start_ns,
            marker_hex: hex::encode(current.marker),
        });
        Ok(())
    }

    fn open_file(&mut self, window_start_ns: i64) -> Result<OpenAvroFile> {
        let path = self.file_path(window_start_ns);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        if let Some(existing_path) = find_avro_file_by_start(&path, window_start_ns)? {
            if let Some(marker) = self.known_markers.get(&window_start_ns).copied() {
                if existing_path != path {
                    fs::rename(&existing_path, &path).with_context(|| {
                        format!(
                            "failed to rename {} -> {} for Avro append",
                            existing_path.display(),
                            path.display()
                        )
                    })?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .with_context(|| format!("failed to open {}", path.display()))?;
                let writer = Writer::append_to_with_codec(
                    self.schema,
                    BufWriter::new(file),
                    self.codec,
                    marker,
                );
                return Ok(OpenAvroFile {
                    window_start_ns,
                    marker,
                    path,
                    writer,
                });
            }
            if existing_path == path {
                bail!(
                    "refusing to append to {} without a known Avro marker",
                    path.display()
                );
            }
        }
        let marker: [u8; 16] = rand::random();
        self.known_markers.insert(window_start_ns, marker);
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        let mut writer = Writer::builder()
            .schema(self.schema)
            .writer(BufWriter::new(file))
            .codec(self.codec)
            .marker(marker)
            .build();
        writer
            .add_user_metadata("dataset_kind".to_string(), self.dataset_kind.as_str())
            .context("failed to add Drake Avro metadata dataset_kind")?;
        writer
            .add_user_metadata("exchange".to_string(), "drake")
            .context("failed to add Drake Avro metadata exchange")?;
        writer
            .add_user_metadata("market_id".to_string(), self.market.id.to_string())
            .context("failed to add Drake Avro metadata market_id")?;
        writer
            .add_user_metadata("symbol".to_string(), self.market.symbol.clone())
            .context("failed to add Drake Avro metadata symbol")?;
        writer
            .add_user_metadata(
                "instrument".to_string(),
                format!("DRAKE.{}", self.market.symbol),
            )
            .context("failed to add Drake Avro metadata instrument")?;
        writer
            .add_user_metadata(
                "trading_address".to_string(),
                address_hex(&self.trading_address),
            )
            .context("failed to add Drake Avro metadata trading_address")?;
        writer
            .add_user_metadata(
                "order_book_address".to_string(),
                address_hex(&self.market.order_book_address),
            )
            .context("failed to add Drake Avro metadata order_book_address")?;
        writer
            .add_user_metadata("schema_version".to_string(), "v1")
            .context("failed to add Drake Avro metadata schema_version")?;
        writer
            .add_user_metadata("window_start_ns".to_string(), window_start_ns.to_string())
            .context("failed to add Drake Avro metadata window_start_ns")?;
        writer
            .add_user_metadata(
                "window_end_ns".to_string(),
                self.segment_end_for(window_start_ns).to_string(),
            )
            .context("failed to add Drake Avro metadata window_end_ns")?;
        Ok(OpenAvroFile {
            window_start_ns,
            marker,
            path,
            writer,
        })
    }

    fn file_path(&self, window_start_ns: i64) -> PathBuf {
        market_window_dir(
            &self.data_dir.join(self.dataset_kind.as_str()),
            self.market.id,
            window_start_ns,
        )
        .join(format!("{window_start_ns}.avro"))
    }

    fn segment_start_for(&self, timestamp_ns: i64) -> i64 {
        self.segment_duration_ns
            .map(|duration_ns| live_segment_start_for(timestamp_ns, 0, Some(duration_ns)))
            .unwrap_or_else(|| floor_to_window_start(timestamp_ns))
    }

    fn segment_end_for(&self, window_start_ns: i64) -> i64 {
        self.segment_duration_ns
            .map(|duration_ns| live_segment_end_for(window_start_ns, Some(duration_ns)))
            .unwrap_or(window_start_ns + THREE_HOURS_NS)
    }
}
