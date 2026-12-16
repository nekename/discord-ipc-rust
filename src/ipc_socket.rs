use crate::utils::{get_pipe_path, pack, unpack};
use crate::{DiscordRPCError, Result};

use std::sync::Arc;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};

#[cfg(target_family = "unix")]
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};

#[cfg(target_family = "windows")]
use tokio::{
    io::{ReadHalf, WriteHalf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
};

#[cfg(target_family = "windows")]
type ReadHalfType = ReadHalf<NamedPipeClient>;
#[cfg(target_family = "windows")]
type WriteHalfType = WriteHalf<NamedPipeClient>;

#[cfg(target_family = "unix")]
type ReadHalfType = OwnedReadHalf;
#[cfg(target_family = "unix")]
type WriteHalfType = OwnedWriteHalf;

#[derive(Clone)]
pub struct DiscordIpcSocket {
    read_half: Arc<Mutex<ReadHalfType>>,
    write_half: Arc<Mutex<WriteHalfType>>,
}

impl DiscordIpcSocket {
    #[cfg(target_os = "windows")]
    async fn get_inner_socket() -> Result<(ReadHalfType, WriteHalfType)> {
        let path = match get_pipe_path() {
            Some(p) => p,
            None => return Result::Err(DiscordRPCError::PipeNotFound),
        };

        // Discord keeps one pipe instance waiting for a client and opens the next one only after
        // that instance is taken. Probing the path in get_pipe_path() takes it, so the open below
        // can find every instance busy until Discord catches up: retry instead of giving up.
        const ERROR_PIPE_BUSY: i32 = 231;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);
        const MAX_ATTEMPTS: u32 = 40;

        for _ in 0..MAX_ATTEMPTS {
            match ClientOptions::new().open(&path) {
                Ok(client) => {
                    let (read_half, write_half) = tokio::io::split(client);
                    return Ok((read_half, write_half));
                }
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(RETRY_DELAY).await;
                }
                Err(_) => break,
            }
        }

        Err(DiscordRPCError::CouldNotConnect)
    }

    #[cfg(target_family = "unix")]
    async fn get_inner_socket() -> Result<(ReadHalfType, WriteHalfType)> {
        let path = match get_pipe_path() {
            Some(p) => p,
            None => return Result::Err(DiscordRPCError::PipeNotFound),
        };

        if let Ok(socket) = UnixStream::connect(&path).await {
            return Ok(socket.into_split());
        }

        Err(DiscordRPCError::CouldNotConnect)
    }

    pub async fn new() -> Result<Self> {
        let (read_half, write_half) = Self::get_inner_socket().await?;
        Ok(Self {
            read_half: Arc::new(Mutex::new(read_half)),
            write_half: Arc::new(Mutex::new(write_half)),
        })
    }

    pub async fn write(&mut self, buf: &[u8]) -> Result<()> {
        let mut socket = self.write_half.lock().await;
        socket.write_all(buf).await?;
        Ok(())
    }

    pub async fn read(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut socket = self.read_half.lock().await;
        socket.read_exact(buf).await?;
        Ok(())
    }

    pub async fn send(&mut self, data: &str, opcode: u8) -> Result<()> {
        let mut packet = pack(opcode.into(), data.len() as u32)?;

        packet.extend(data.as_bytes());

        self.write(&packet).await?;

        Ok(())
    }

    pub async fn recv(&mut self) -> Result<(u32, String)> {
        let mut header = [0u8; 8];
        self.read(&mut header).await?;
        let (op, length) = unpack(header.to_vec())?;

        let mut data = vec![0u8; length as usize];
        self.read(&mut data).await?;

        let response = String::from_utf8(data)?;

        Ok((op, response))
    }
}
