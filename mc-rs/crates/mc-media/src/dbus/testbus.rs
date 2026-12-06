//! A fake bus for the Linux tests: the server side of the handshake on one end of a socket pair,
//! `Hello` answered with `:1.1`, and every other method call the client sends handed to a handler,
//! which returns the messages to send back.

use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::connection::read_message;
use super::wire::{Kind, Message, Value};
use super::BUS_NAME;

/// The serving side. Dropping it shuts the socket down.
pub(crate) struct TestBus {
    writer: Arc<Mutex<UnixStream>>,
    serials: Arc<AtomicU32>,
    handshake: Arc<Mutex<String>>,
    received: Arc<Mutex<Vec<Message>>>,
}

impl TestBus {
    /// Serves `stream` on a thread of its own.
    pub(crate) fn serve(
        stream: UnixStream,
        mut handler: impl FnMut(&Message) -> Vec<Message> + Send + 'static,
    ) -> Self {
        let bus = Self {
            writer: Arc::new(Mutex::new(stream.try_clone().expect("clone the socket"))),
            serials: Arc::new(AtomicU32::new(1000)),
            handshake: Arc::default(),
            received: Arc::default(),
        };
        let writer = Arc::clone(&bus.writer);
        let serials = Arc::clone(&bus.serials);
        let handshake = Arc::clone(&bus.handshake);
        let received = Arc::clone(&bus.received);
        std::thread::spawn(move || {
            let mut input = BufReader::new(stream);
            if serve_handshake(&mut input, &writer, &handshake).is_err() {
                return;
            }
            while let Ok(Some(bytes)) = read_message(&mut input) {
                let Ok(message) = Message::decode(&bytes) else {
                    continue;
                };
                received.lock().unwrap().push(message.clone());
                let replies = if message.kind != Kind::MethodCall {
                    Vec::new()
                } else if message.destination.as_deref() == Some(BUS_NAME)
                    && message.member.as_deref() == Some("Hello")
                {
                    vec![Message::method_return(
                        &message,
                        vec![Value::Str(":1.1".to_owned())],
                    )]
                } else {
                    handler(&message)
                };
                for reply in replies {
                    send(&writer, &serials, reply);
                }
            }
        });
        bus
    }

    /// Sends `message` now (a signal, a late reply, a call to the client).
    pub(crate) fn emit(&self, message: Message) {
        send(&self.writer, &self.serials, message);
    }

    /// Sends bytes as they are.
    pub(crate) fn send_raw(&self, bytes: &[u8]) {
        let _ = self.writer.lock().unwrap().write_all(bytes);
    }

    /// Closes the connection from the bus's side.
    pub(crate) fn close(&self) {
        let _ = self.writer.lock().unwrap().shutdown(Shutdown::Both);
    }

    /// The client's `AUTH` line.
    pub(crate) fn handshake(&self) -> String {
        self.handshake.lock().unwrap().clone()
    }

    /// Every message the client sent, oldest first.
    pub(crate) fn received(&self) -> Vec<Message> {
        self.received.lock().unwrap().clone()
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        self.close();
    }
}

fn send(writer: &Mutex<UnixStream>, serials: &AtomicU32, mut message: Message) {
    if message.serial == 0 {
        message.serial = serials.fetch_add(1, Ordering::Relaxed);
    }
    if message.sender.is_none() {
        message.sender = Some(BUS_NAME.to_owned());
    }
    let bytes = message.encode().expect("a test message encodes");
    let _ = writer.lock().unwrap().write_all(&bytes);
}

/// The bus's side of the handshake: `OK` for a claimed user id, or `DATA` first without one.
fn serve_handshake(
    input: &mut impl Read,
    writer: &Mutex<UnixStream>,
    handshake: &Mutex<String>,
) -> io::Result<()> {
    let refused = || io::Error::new(io::ErrorKind::InvalidData, "unexpected handshake");
    let mut nul = [0u8; 1];
    input.read_exact(&mut nul)?;
    if nul[0] != 0 {
        return Err(refused());
    }
    let first = line(input)?;
    handshake.lock().unwrap().clone_from(&first);
    if first == "AUTH EXTERNAL" {
        writer.lock().unwrap().write_all(b"DATA\r\n")?;
        if line(input)? != "DATA" {
            return Err(refused());
        }
    } else if !first.starts_with("AUTH EXTERNAL ") {
        writer.lock().unwrap().write_all(b"REJECTED EXTERNAL\r\n")?;
        return Err(refused());
    }
    writer
        .lock()
        .unwrap()
        .write_all(b"OK 00112233445566778899aabbccddeeff\r\n")?;
    if line(input)? != "BEGIN" {
        return Err(refused());
    }
    Ok(())
}

fn line(input: &mut impl Read) -> io::Result<String> {
    let mut text = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        input.read_exact(&mut byte)?;
        match byte[0] {
            b'\n' => break,
            b'\r' => {}
            other => text.push(other),
        }
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}
