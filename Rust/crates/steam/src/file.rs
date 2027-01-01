//! Only the declared archive body can leave the authenticated Steam stream.
//! Negotiation, acceptance, hashes and commit receipts always stay there.
use crate::PeerStream;
use std::{
    io::{self, Read, Write},
    sync::Arc,
};

#[derive(Clone, Copy)]
pub enum Event<'a> {
    Trace(&'a str),
    Selecting,
    Route(&'a str, u64),
    Bytes(u64, u64),
}
pub type Observer = Arc<dyn Fn(Event<'_>) + Send + Sync>;

const FRAME: usize = 1024 * 1024;
pub trait Lane: Send {
    fn send(&mut self, data: &[u8]) -> io::Result<()>;
    fn receive(&mut self, data: &mut [u8]) -> io::Result<usize>;
    fn name(&self) -> &str {
        "LAN"
    }
}
pub type Selector =
    Arc<dyn Fn(&mut PeerStream, bool, u64) -> io::Result<Option<Box<dyn Lane>>> + Send + Sync>;
pub trait FileIo: Read + Write {
    fn select(&mut self, _send: bool, _size: u64) -> io::Result<Option<Box<dyn Lane>>> {
        Ok(None)
    }
    fn event(&self, _event: Event<'_>) {}
    fn submitted(&mut self, done: u64, size: u64) {
        self.event(Event::Bytes(done, size))
    }
    fn cancelled(&self) -> bool {
        false
    }
}
impl FileIo for std::net::TcpStream {}

pub struct Body<'a, S> {
    stream: &'a mut S,
    direct: Option<Box<dyn Lane>>,
    size: u64,
    done: u64,
    cache: Vec<u8>,
    at: usize,
}
impl<'a, S: FileIo> Body<'a, S> {
    pub fn new(stream: &'a mut S, send: bool, size: u64) -> io::Result<Self> {
        stream.event(Event::Selecting);
        let direct = if size > 0 {
            stream.select(send, size)?
        } else {
            None
        };
        stream.event(Event::Route(
            direct.as_ref().map_or("Steam", |d| d.name()),
            0,
        ));
        Ok(Self {
            stream,
            direct,
            size,
            done: 0,
            cache: Vec::new(),
            at: 0,
        })
    }
    fn check(&self) -> io::Result<()> {
        if self.stream.cancelled() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }
    fn fallback(&mut self) {
        self.direct.take();
        self.stream.event(Event::Trace(
            "Прямой канал прерван, продолжение через Steam.",
        ));
        self.stream.event(Event::Route("Steam", self.done));
    }
}

impl<S: FileIo> Write for Body<'_, S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.check()?;
        let n = data.len().min(FRAME).min((self.size - self.done) as usize);
        if n == 0 {
            return Ok(0);
        }
        if let Some(channel) = &mut self.direct {
            let failed = channel.send(&data[..n]).is_err();
            let end = self.done + n as u64;
            if failed || end == self.size {
                // A lost TLS ACK is ambiguous. Close the socket first. The
                // receiver reports its last complete frame via Steam, even
                // when it already received the entire file.
                if failed {
                    self.direct.take();
                }
                let mut offset = [0; 8];
                self.stream.read_exact(&mut offset)?;
                let committed = u64::from_be_bytes(offset);
                if committed == self.done && failed {
                    self.fallback();
                    return self.write(&data[..n]);
                }
                if committed != end {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            self.done = end;
            self.stream.event(Event::Bytes(end, self.size));
            if failed && end < self.size {
                self.fallback()
            }
            Ok(n)
        } else {
            let written = self.stream.write(&data[..n])?;
            self.done += written as u64;
            self.stream.submitted(self.done, self.size);
            Ok(written)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
impl<S: FileIo> Read for Body<'_, S> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        if data.is_empty() {
            return Ok(0);
        }
        if self.at == self.cache.len() {
            if self.done == self.size {
                return Ok(0);
            }
            let left = (self.size - self.done) as usize;
            if let Some(channel) = &mut self.direct {
                self.cache.resize(FRAME.min(left), 0);
                self.at = 0;
                match channel.receive(&mut self.cache) {
                    Ok(n) if n > 0 && n <= self.cache.len() => {
                        self.cache.truncate(n);
                        self.done += n as u64;
                        self.stream.event(Event::Bytes(self.done, self.size));
                    }
                    _ => {
                        self.cache.clear();
                        self.fallback();
                    }
                }
                if self.direct.is_none() || self.done == self.size {
                    self.stream.write_all(&self.done.to_be_bytes())?;
                    self.stream.flush()?;
                }
            }
            if self.direct.is_none() {
                let limit = left.min(data.len());
                let n = self.stream.read(&mut data[..limit])?;
                self.done += n as u64;
                self.stream.event(Event::Bytes(self.done, self.size));
                return Ok(n);
            }
        }
        let n = data.len().min(self.cache.len() - self.at);
        data[..n].copy_from_slice(&self.cache[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
