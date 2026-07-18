use super::writer::RotatingAvroWriterInner;
use super::*;
use std::{sync::mpsc, thread};

const BACKGROUND_WRITER_QUEUE_CAPACITY: usize = 65_536;

type WriterReply<T> = std::result::Result<T, String>;

pub(super) struct BackgroundRotatingAvroWriter {
    sender: mpsc::SyncSender<WriterCommand>,
    handle: Option<thread::JoinHandle<()>>,
}

enum WriterCommand {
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
        reply: mpsc::Sender<WriterReply<Option<PersistedOpenFile>>>,
    },
    Shutdown {
        reply: mpsc::Sender<WriterReply<()>>,
    },
}

impl BackgroundRotatingAvroWriter {
    pub(super) fn spawn(writer: RotatingAvroWriterInner) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(BACKGROUND_WRITER_QUEUE_CAPACITY);
        let handle = thread::Builder::new()
            .name("kuru-avro-writer".to_string())
            .spawn(move || background_writer_loop(writer, receiver))
            .context("failed to spawn Kuru Avro writer")?;
        Ok(Self {
            sender,
            handle: Some(handle),
        })
    }

    pub(super) fn append(&mut self, timestamp_ns: i64, value: Value) -> Result<()> {
        self.sender
            .send(WriterCommand::Append {
                timestamp_ns,
                value,
            })
            .context("failed to queue Kuru Avro append")
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.request(|reply| WriterCommand::Flush { reply })
    }

    pub(super) fn close(&mut self) -> Result<()> {
        self.request(|reply| WriterCommand::Close { reply })
    }

    pub(super) fn close_expired(&mut self, now_ns: i64) -> Result<()> {
        self.request(|reply| WriterCommand::CloseExpired { now_ns, reply })
    }

    pub(super) fn current_file_state(&mut self) -> Result<Option<PersistedOpenFile>> {
        self.request(|reply| WriterCommand::CurrentFileState { reply })
    }

    fn request<T>(
        &self,
        build_command: impl FnOnce(mpsc::Sender<WriterReply<T>>) -> WriterCommand,
    ) -> Result<T> {
        let (reply, response) = mpsc::channel();
        self.sender
            .send(build_command(reply))
            .context("failed to send command to Kuru Avro writer")?;
        response
            .recv()
            .context("Kuru Avro writer dropped command response")?
            .map_err(|error| anyhow!(error))
    }
}

impl Drop for BackgroundRotatingAvroWriter {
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

fn background_writer_loop(
    mut writer: RotatingAvroWriterInner,
    receiver: mpsc::Receiver<WriterCommand>,
) {
    let mut error: Option<String> = None;
    for command in receiver {
        match command {
            WriterCommand::Append {
                timestamp_ns,
                value,
            } => {
                if error.is_none() {
                    if let Err(err) = writer.append(timestamp_ns, value) {
                        error = Some(format!("{err:#}"));
                    }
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

fn run_writer_command<T>(
    writer: &mut RotatingAvroWriterInner,
    error: &mut Option<String>,
    command: impl FnOnce(&mut RotatingAvroWriterInner) -> Result<T>,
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
