use std::fs::File;
use std::io::{self, Write};

#[cfg(feature = "async-io")]
use tokio::io::AsyncWriteExt;
#[cfg(feature = "async-io")]
use tokio::runtime::Handle;
#[cfg(feature = "async-io")]
use tokio::sync::{mpsc, oneshot};

#[derive(Debug)]
pub enum CsvSink {
    Sync(std::io::BufWriter<File>),

    #[cfg(feature = "async-io")]
    Async {
        tx: mpsc::Sender<String>,
        done: oneshot::Receiver<io::Result<()>>,
    },
}

impl CsvSink {
    pub fn new(file: File) -> Self {
        #[cfg(feature = "async-io")]
        if let Ok(runtime) = Handle::try_current() {
            let (tx, mut rx) = mpsc::channel::<String>(1024);
            let (done_tx, done) = oneshot::channel();

            runtime.spawn(async move {
                let mut writer =
                    tokio::io::BufWriter::with_capacity(65536, tokio::fs::File::from_std(file));

                let result = async {
                    while let Some(row) = rx.recv().await {
                        writer.write_all(row.as_bytes()).await?;
                    }

                    writer.flush().await
                }
                .await;

                let _ = done_tx.send(result);
            });

            return Self::Async { tx, done };
        }

        Self::Sync(std::io::BufWriter::with_capacity(65536, file))
    }

    pub fn write_row(&mut self, mut row: String) -> io::Result<()> {
        row.push_str("\r\n");

        match self {
            Self::Sync(writer) => writer.write_all(row.as_bytes()),

            #[cfg(feature = "async-io")]
            Self::Async { tx, .. } => tx
                .blocking_send(row)
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "CSV writer closed")),
        }
    }

    pub fn finish(self) -> io::Result<()> {
        match self {
            Self::Sync(mut writer) => writer.flush(),

            #[cfg(feature = "async-io")]
            Self::Async { tx, done } => {
                drop(tx);

                done.blocking_recv()
                    .map_err(|_| io::Error::other("CSV writer terminated unexpectedly"))?
            }
        }
    }
}
