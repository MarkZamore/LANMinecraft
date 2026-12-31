//! Framing is inside TLS. Acknowledgements count bytes accepted by the Java
//! pipe. On reconnect both ends exchange those offsets before replay, dropping
//! partial TLS frames from the previous socket. No second copy of the world.
use super::*;
use std::collections::VecDeque;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

const BLOCK: usize = 32 * 1024;
const WINDOW: usize = 4 * 1024 * 1024;
const FIN: u16 = u16::MAX;
const DEAD: Duration = Duration::from_secs(6);
#[derive(Default)]
pub(super) struct Session {
    pub(super) received: u64,
    pub(super) base: u64,
    pending: VecDeque<u8>,
    eof: bool,
}

impl Session {
    fn acknowledge(&mut self, n: u64, sent: u64) -> Result<()> {
        ensure!(
            n >= self.base && n <= sent && n - self.base <= self.pending.len() as u64,
            "invalid offset"
        );
        self.pending.drain(..(n - self.base) as usize);
        self.base = n;
        Ok(())
    }

    pub async fn pump(
        &mut self,
        mut channel: Channel,
        stdin: &mut (impl AsyncRead + Unpin),
        stdout: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool> {
        let exchange = async {
            channel.write_u64(self.received).await?;
            channel.flush().await?;
            channel.read_u64().await
        };
        let Ok(Ok(mut sent)) = timeout(DEAD, exchange).await else {
            return Ok(false);
        };
        self.acknowledge(sent, self.base + self.pending.len() as u64)?;
        let (mut reader, mut writer) = io::split(channel);
        let mut last_ack = self.received;
        let mut count = 0;
        let mut flushing = false;
        let mut outgoing = Vec::with_capacity(BLOCK + 10);
        let mut plain = vec![0; BLOCK];
        let mut incoming = vec![0; BLOCK];
        let mut last_send = Instant::now();
        loop {
            // Keep the read future alive while the other direction makes
            // progress. read_exact is not cancellation safe between frames.
            let (ack, n) = {
                let read = async {
                    let ack = reader.read_u64().await?;
                    let n = reader.read_u16().await?;
                    if n as usize <= BLOCK {
                        reader.read_exact(&mut incoming[..n as usize]).await?;
                    }
                    io::Result::Ok((ack, n))
                };
                let mut read = std::pin::pin!(timeout(DEAD, read));
                loop {
                    let off = (sent - self.base) as usize;

                    if outgoing.is_empty() && !flushing {
                        count = (self.pending.len() - off).min(BLOCK);
                        if count > 0
                            || self.received - last_ack >= 65536
                            || last_send.elapsed() >= Duration::from_secs(1)
                            || self.eof
                        {
                            outgoing.extend(self.received.to_be_bytes());
                            let size = if self.eof && count == 0 {
                                FIN
                            } else {
                                count as u16
                            };
                            outgoing.extend(size.to_be_bytes());
                            outgoing.extend(self.pending.range(off..off + count));
                            last_ack = self.received;
                        }
                    }
                    let cap = (WINDOW - self.pending.len()).min(BLOCK);
                    let pause = last_send + Duration::from_secs(1);
                    tokio::select! {
                        packet = &mut read => match packet {
                            Ok(Ok(frame)) => break frame,
                            _ => return Ok(false),
                        },
                        got = stdin.read(&mut plain[..cap]), if cap != 0 && !self.eof && outgoing.is_empty() && !flushing => {
                            let len = got?;
                            self.eof = len == 0;
                            self.pending.extend(&plain[..len]);
                        }
                        _ = tokio::time::sleep_until(pause), if outgoing.is_empty() && !flushing => {}
                        // Never wait exclusively for a congested writer: both
                        // peers must be able to drain their TLS read buffers.
                        r = async {
                            if flushing {
                                writer.flush().await.map(|()| None)
                            } else {
                                writer.write(&outgoing).await.map(Some)
                            }
                        }, if flushing || !outgoing.is_empty() => match r {
                            Ok(None) => {
                                if self.eof && count == 0 {return Ok(true)}
                                flushing = false;
                                last_send = Instant::now();
                            }
                            Ok(Some(0)) | Err(_) => return Ok(self.eof && count == 0),
                            Ok(Some(bytes)) => {
                                outgoing.drain(..bytes);
                                if outgoing.is_empty() {
                                    sent += count as u64;
                                    flushing = true;
                                }
                            }
                        }
                    }
                }
            };
            self.acknowledge(ack, sent)?;
            if n == FIN {
                return Ok(true);
            }
            ensure!(n as usize <= BLOCK, "oversize");
            if n > 0 {
                stdout.write_all(&incoming[..n as usize]).await?;
                stdout.flush().await?;
                self.received += n as u64;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_cannot_roll_back_or_skip_bytes() {
        let mut s = Session {
            pending: VecDeque::from(*b"abcdef"),
            ..Default::default()
        };
        s.acknowledge(3, 5).unwrap();
        assert_eq!(s.pending, b"def");
        assert!(s.acknowledge(2, 5).is_err());
        assert!(s.acknowledge(6, 5).is_err());
        assert!(s.acknowledge(7, 7).is_err());
        s.acknowledge(6, 6).unwrap();
        assert!(s.pending.is_empty());
    }
}
