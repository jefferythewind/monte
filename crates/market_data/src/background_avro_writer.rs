use anyhow::{Context, Result, anyhow};
use apache_avro::types::Value;
use std::{sync::mpsc, thread};

const BACKGROUND_WRITER_QUEUE_CAPACITY: usize = 65_536;

type WriterReply<T> = std::result::Result<T, String>;

pub(crate) trait BackgroundAvroWriterBackend: Send + 'static {
    type FileState: Send + 'static;

    fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()>;
    fn flush(&mut self) -> Result<()>;
    fn close(&mut self) -> Result<()>;
    fn close_expired(&mut self, now_ns: i64) -> Result<()>;
    fn current_file_state(&self) -> Option<Self::FileState>;
}

pub(crate) struct BackgroundAvroWriter<W: BackgroundAvroWriterBackend> {
    sender: mpsc::SyncSender<WriterCommand<W::FileState>>,
    handle: Option<thread::JoinHandle<()>>,
    label: &'static str,
}

enum WriterCommand<FileState> {
    Append {
        timestamp_ns: i64,
        value: Value,
    },
    Flush {
        reply: mpsc::Sender<WriterReply<()>>,
    },
    Close {
        reply: mpsc::Sender<WriterReply<()>>,
    },
    CloseExpired {
        now_ns: i64,
        reply: mpsc::Sender<WriterReply<()>>,
    },
    CurrentFileState {
        reply: mpsc::Sender<WriterReply<Option<FileState>>>,
    },
    Shutdown {
        reply: mpsc::Sender<WriterReply<()>>,
    },
}

impl<W: BackgroundAvroWriterBackend> BackgroundAvroWriter<W> {
    pub(crate) fn spawn(
        label: &'static str,
        thread_name: impl Into<String>,
        writer: W,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(BACKGROUND_WRITER_QUEUE_CAPACITY);
        let handle = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || background_writer_loop(writer, receiver))
            .with_context(|| format!("failed to spawn {label}"))?;
        Ok(Self {
            sender,
            handle: Some(handle),
            label,
        })
    }

    pub(crate) fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        self.sender
            .send(WriterCommand::Append {
                timestamp_ns,
                value,
            })
            .with_context(|| format!("failed to queue append for {}", self.label))
    }

    pub(crate) fn flush(&mut self) -> Result<()> {
        self.request(|reply| WriterCommand::Flush { reply })
    }

    pub(crate) fn close(&mut self) -> Result<()> {
        self.request(|reply| WriterCommand::Close { reply })
    }

    pub(crate) fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        self.request(|reply| WriterCommand::CloseExpired { now_ns, reply })
    }

    pub(crate) fn current_file_state(&mut self) -> Result<Option<W::FileState>> {
        self.request(|reply| WriterCommand::CurrentFileState { reply })
    }

    fn request<T>(
        &self,
        build_command: impl FnOnce(mpsc::Sender<WriterReply<T>>) -> WriterCommand<W::FileState>,
    ) -> Result<T> {
        let (reply, response) = mpsc::channel();
        self.sender
            .send(build_command(reply))
            .with_context(|| format!("failed to send command to {}", self.label))?;
        response
            .recv()
            .with_context(|| format!("{} dropped command response", self.label))?
            .map_err(|error| anyhow!(error))
    }
}

impl<W: BackgroundAvroWriterBackend> Drop for BackgroundAvroWriter<W> {
    fn drop(&mut self) {
        let (reply, response) = mpsc::channel();
        if self.sender.send(WriterCommand::Shutdown { reply }).is_ok() {
            let _ = response.recv();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn background_writer_loop<W: BackgroundAvroWriterBackend>(
    mut writer: W,
    receiver: mpsc::Receiver<WriterCommand<W::FileState>>,
) {
    let mut error: Option<String> = None;
    for command in receiver {
        match command {
            WriterCommand::Append {
                timestamp_ns,
                value,
            } => {
                if error.is_none()
                    && let Err(err) = writer.append(timestamp_ns, value)
                {
                    error = Some(format!("{err:#}"));
                }
            }
            WriterCommand::Flush { reply } => {
                let _ = reply.send(run_writer_command(&mut writer, &mut error, |writer| {
                    writer.flush()
                }));
            }
            WriterCommand::Close { reply } => {
                let _ = reply.send(run_writer_command(&mut writer, &mut error, |writer| {
                    writer.close()
                }));
            }
            WriterCommand::CloseExpired { now_ns, reply } => {
                let _ = reply.send(run_writer_command(&mut writer, &mut error, |writer| {
                    writer.close_expired(now_ns)
                }));
            }
            WriterCommand::CurrentFileState { reply } => {
                let result = if let Some(error) = &error {
                    Err(error.clone())
                } else {
                    Ok(writer.current_file_state())
                };
                let _ = reply.send(result);
            }
            WriterCommand::Shutdown { reply } => {
                let result = run_writer_command(&mut writer, &mut error, |writer| writer.close());
                let _ = reply.send(result);
                break;
            }
        }
    }
    if error.is_none() {
        let _ = writer.close();
    }
}

fn run_writer_command<W: BackgroundAvroWriterBackend, T>(
    writer: &mut W,
    error: &mut Option<String>,
    command: impl FnOnce(&mut W) -> Result<T>,
) -> WriterReply<T> {
    if let Some(error) = error.clone() {
        return Err(error);
    }
    match command(writer) {
        Ok(value) => Ok(value),
        Err(err) => {
            let message = format!("{err:#}");
            *error = Some(message.clone());
            Err(message)
        }
    }
}
