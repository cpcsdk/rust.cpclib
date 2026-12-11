//! The card over TCP: the PC's client, and a server for a card that runs on a computer (the
//! emulated card of bemu). A connection carries requests and their responses, one at a time.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::string::{String, ToString};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use std::vec::Vec;

use crate::protocol::{ProtocolError, Request, Response};

fn protocol_error(error: ProtocolError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// Read the stream until `decode` finds a frame.
fn read_frame<T>(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    decode: impl Fn(&[u8]) -> Result<Option<(T, usize)>, ProtocolError>
) -> io::Result<Option<T>> {
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if let Some((frame, used)) = decode(buffer).map_err(protocol_error)? {
            buffer.drain(..used);
            return Ok(Some(frame));
        }
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return if buffer.is_empty() {
                Ok(None)
            }
            else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        buffer.extend_from_slice(&chunk[..count]);
    }
}

/// `address`, with the card's default port when it names a host alone (a name, an IPv4 address,
/// an IPv6 one bare or in brackets).
fn with_default_port(address: &str) -> String {
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        std::format!("[{address}]:{}", crate::DEFAULT_PORT)
    }
    else if !address.contains(':') || (address.starts_with('[') && address.ends_with(']')) {
        std::format!("{address}:{}", crate::DEFAULT_PORT)
    }
    else {
        address.to_string()
    }
}

/// The PC's side.
pub struct Client {
    stream: TcpStream,
    buffer: Vec<u8>
}

impl Client {
    /// Connect to the card at `address` (`host` alone: the default port).
    pub fn connect(address: &str) -> io::Result<Self> {
        let address = with_default_port(address);
        let target = address
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, address.clone()))?;
        let stream = TcpStream::connect_timeout(&target, Duration::from_secs(5))?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        Ok(Self {
            stream,
            buffer: Vec::new()
        })
    }

    pub fn request(&mut self, request: &Request) -> io::Result<Response> {
        self.stream.write_all(&request.encode())?;
        read_frame(&mut self.stream, &mut self.buffer, Response::decode)?
            .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// The request, its error response an `Err`; the text of the answer.
    pub fn call(&mut self, request: &Request) -> Result<Vec<u8>, String> {
        match self.request(request).map_err(|e| e.to_string())? {
            Response::Ok(payload) => Ok(payload),
            Response::Error(message) => Err(message)
        }
    }
}

/// A request received by the [`Server`], waiting for the card's response.
pub struct Pending {
    pub request: Request,
    reply: Sender<Response>
}

impl Pending {
    pub fn reply(self, response: Response) {
        let _ = self.reply.send(response);
    }
}

/// A card's server: threads accept the connections and read their requests; the card takes them
/// with [`Server::try_next`] when it has time (an emulator between two frames, say).
pub struct Server {
    incoming: Receiver<Pending>,
    address: std::net::SocketAddr
}

impl Server {
    /// Listen on `address` (`127.0.0.1:6128`; port 0: any free one, see [`Server::address`]).
    pub fn listen(address: impl ToSocketAddrs) -> io::Result<Self> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let (sender, incoming) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sender = sender.clone();
                std::thread::spawn(move || {
                    let _ = Self::serve(stream, sender);
                });
            }
        });
        Ok(Self { incoming, address })
    }

    fn serve(mut stream: TcpStream, sender: Sender<Pending>) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let mut buffer = Vec::new();
        loop {
            let request = match read_frame(&mut stream, &mut buffer, Request::decode) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error) => {
                    let _ = stream.write_all(&Response::error(&error).encode());
                    return Err(error);
                }
            };
            let (reply, response) = channel();
            if sender.send(Pending { request, reply }).is_err() {
                return Ok(());
            }
            let response = response
                .recv()
                .unwrap_or_else(|_| Response::error("the card is gone"));
            stream.write_all(&response.encode())?;
        }
    }

    pub fn address(&self) -> std::net::SocketAddr {
        self.address
    }

    /// The next request received, if any.
    pub fn try_next(&self) -> Option<Pending> {
        self.incoming.try_recv().ok()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::card::Card;

    #[test]
    fn a_client_talks_to_a_card_through_a_server() {
        let server = Server::listen("127.0.0.1:0").unwrap();
        let address = server.address().to_string();
        let worker = std::thread::spawn(move || {
            let mut client = Client::connect(&address).unwrap();
            let hello = client.call(&Request::Hello).unwrap();
            let error = client
                .call(&Request::PutSna(std::vec![1, 2, 3]))
                .unwrap_err();
            (String::from_utf8(hello).unwrap(), error)
        });
        let mut card = Card::new();
        let mut served = 0;
        while served < 2 {
            if let Some(pending) = server.try_next() {
                let response = card.handle(pending.request.clone());
                pending.reply(response);
                served += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (hello, error) = worker.join().unwrap();
        assert!(hello.starts_with("DevCart protocol 2"), "{hello}");
        assert!(error.contains("snapshot"), "{error}");
    }

    #[test]
    fn a_host_alone_gets_the_default_port() {
        assert_eq!(with_default_port("192.168.1.40"), "192.168.1.40:6128");
        assert_eq!(with_default_port("devcart.local"), "devcart.local:6128");
        assert_eq!(with_default_port("::1"), "[::1]:6128");
        assert_eq!(with_default_port("[::1]"), "[::1]:6128");
        assert_eq!(with_default_port("[::1]:7000"), "[::1]:7000");
        assert_eq!(with_default_port("127.0.0.1:7000"), "127.0.0.1:7000");
    }
}
