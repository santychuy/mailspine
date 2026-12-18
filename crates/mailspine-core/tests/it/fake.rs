//! Scripted fake IMAP/SMTP server: one [`Script`] per accepted connection.
//!
//! ```ignore
//! let fake = Fake::start(vec![Script::new()
//!     .send("* OK ready")
//!     .expect("LOGIN", &["{tag} OK done"])
//!     .expect("IDLE", &["+ idling", "* 1 EXISTS"])
//!     .expect("DONE", &["{tag} OK"])])
//!     .await;
//! // connect to fake.addr(), then: let captured = fake.finish().await;
//! ```

use std::net::SocketAddr;

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{Duration, timeout},
};

#[derive(Debug)]
enum Step {
    Send(String),
    Expect(String, Vec<String>),
    Literal,
    Data,
    Close,
}

/// The conversation for one connection, written without CRLF.
#[derive(Debug, Default)]
pub struct Script(Vec<Step>);

impl Script {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends a line to the client unprompted.
    pub fn send(mut self, line: &str) -> Self {
        self.0.push(Step::Send(line.to_owned()));
        self
    }

    /// Waits for a client line starting with `prefix` (ASCII case-insensitive),
    /// either directly or after its first token, which then becomes the tag
    /// substituted for `{tag}` in `replies`. An empty prefix matches any line.
    pub fn expect(mut self, prefix: &str, replies: &[&str]) -> Self {
        let replies = replies.iter().map(|r| (*r).to_owned()).collect();
        self.0.push(Step::Expect(prefix.to_owned(), replies));
        self
    }

    /// Reads the IMAP literal whose size the client announced as `{N}` on its previous line,
    /// and captures it.
    pub fn literal(mut self) -> Self {
        self.0.push(Step::Literal);
        self
    }

    /// Reads lines up to the SMTP end-of-data line "." and captures them.
    pub fn data(mut self) -> Self {
        self.0.push(Step::Data);
        self
    }

    /// Drops the connection.
    pub fn close(mut self) -> Self {
        self.0.push(Step::Close);
        self
    }
}

/// What the client sent, across all connections in order.
#[derive(Debug, Default)]
pub struct Captured {
    /// Command lines, without CRLF. Literal and data content is not included.
    pub lines: Vec<String>,
    /// Literal and data blocks. A data block has no end-of-data line.
    pub blocks: Vec<Vec<u8>>,
}

type Outcome = (Result<Captured, String>, TcpListener);

pub struct Fake {
    addr: SocketAddr,
    task: JoinHandle<Outcome>,
}

impl Fake {
    pub async fn start(scripts: Vec<Script>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binding a loopback port");
        let addr = listener
            .local_addr()
            .expect("bound listener has an address");
        let task = tokio::spawn(async move {
            let result = run(&listener, scripts).await;
            (result, listener)
        });
        Self { addr, task }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Waits for every script to finish and returns what the client sent.
    /// Panics on a mismatch, an unfinished script or an extra connection.
    pub async fn finish(self) -> Captured {
        let (result, listener) = timeout(Duration::from_secs(5), self.task)
            .await
            .expect("fake: the client did not complete every script in time")
            .expect("fake: server task panicked");
        let captured = result.unwrap_or_else(|failure| panic!("fake: {failure}"));
        assert!(
            timeout(Duration::ZERO, listener.accept()).await.is_err(),
            "fake: unexpected extra connection after all scripts ran"
        );
        captured
    }
}

async fn run(listener: &TcpListener, scripts: Vec<Script>) -> Result<Captured, String> {
    let mut captured = Captured::default();
    for (n, Script(steps)) in scripts.into_iter().enumerate() {
        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        play(stream, &steps, &mut captured)
            .await
            .map_err(|failure| format!("connection {}: {failure}", n + 1))?;
    }
    Ok(captured)
}

async fn play(stream: TcpStream, steps: &[Step], captured: &mut Captured) -> Result<(), String> {
    let mut io = BufReader::new(stream);
    let mut tag = String::new();
    for (i, step) in steps.iter().enumerate() {
        let fail = |got: &str| format!("step {} {step:?}: client sent {got}", i + 1);
        match step {
            Step::Send(line) => send(&mut io, line, &tag).await?,
            Step::Expect(want, replies) => {
                let line = read_line(&mut io)
                    .await?
                    .ok_or_else(|| fail("<connection closed>"))?;
                if !starts_with(&line, want) {
                    match line
                        .split_once(' ')
                        .filter(|(_, rest)| starts_with(rest, want))
                    {
                        Some((first, _)) => first.clone_into(&mut tag),
                        None => return Err(fail(&format!("{line:?}"))),
                    }
                }
                captured.lines.push(line);
                for reply in replies {
                    send(&mut io, reply, &tag).await?;
                }
            }
            Step::Literal => {
                let len = captured
                    .lines
                    .last()
                    .and_then(|line| line.strip_suffix('}')?.rsplit_once('{')?.1.parse().ok())
                    .ok_or_else(|| fail("no {N} literal size on its previous line"))?;
                let mut block = vec![0; len];
                io.read_exact(&mut block)
                    .await
                    .map_err(|e| fail(&format!("an incomplete literal ({e})")))?;
                captured.blocks.push(block);
            }
            Step::Data => {
                let mut block = Vec::new();
                loop {
                    let line = read_line(&mut io)
                        .await?
                        .ok_or_else(|| fail("<connection closed before the end-of-data line>"))?;
                    if line == "." {
                        break;
                    }
                    block.push(line);
                }
                captured.blocks.push(block.join("\r\n").into_bytes());
            }
            Step::Close => return Ok(()),
        }
    }
    Ok(())
}

fn starts_with(line: &str, want: &str) -> bool {
    line.get(..want.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(want))
}

async fn read_line(io: &mut BufReader<TcpStream>) -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = io.read_line(&mut line).await.map_err(|e| e.to_string())?;
    Ok((read > 0).then(|| line.trim_end_matches(['\r', '\n']).to_owned()))
}

async fn send(io: &mut BufReader<TcpStream>, line: &str, tag: &str) -> Result<(), String> {
    let wire = format!("{}\r\n", line.replace("{tag}", tag));
    io.get_mut()
        .write_all(wire.as_bytes())
        .await
        .map_err(|e| e.to_string())
}
