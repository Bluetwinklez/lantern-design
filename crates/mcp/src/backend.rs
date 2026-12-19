// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Where MCP tool calls end up: a control-channel method call.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use lantern_design_engine::control_token;
use serde_json::{Value, json};

/// Something that answers control-channel methods (`engine.execute`, `document.inspect`,
/// `ui.pointer`, `ui.render`, …). See `lantern_design_ui_egui::control` for the full list.
pub trait Backend {
    /// Call one method. `Ok` carries the `result`, `Err` the error message.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String>;
    /// True when a real UI is attached (`ui.screenshot`, `ui.click`, dialogs… work).
    fn has_ui(&self) -> bool;
    /// Write `bytes` to the file at `path` for a tool that was asked to keep a file (the PNG of
    /// `render_page`). A backend that confines file access (see [`crate::Headless`]) applies it
    /// here too.
    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        lantern_design_engine::io::write_file(path, bytes)
    }
    /// Short human description ("headless", "connected to 127.0.0.1:7979").
    fn describe(&self) -> String;
}

/// A running Lantern Design app, reached through its loopback control port.
pub struct Remote {
    addr: String,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
    token: Option<String>,
    next_id: u64,
}

impl Remote {
    /// Connect to a loopback control address, failing fast when nothing is listening.
    pub fn connect(addr: &str) -> std::io::Result<Self> {
        Self::connect_with_remote(addr, false)
    }

    /// Connect to a control address. Non-loopback addresses and hostname resolution require opt-in.
    pub fn connect_with_remote(addr: &str, allow_remote: bool) -> io::Result<Self> {
        let addr = connection_addr(addr, allow_remote)?;
        let mut r = Self { addr, conn: None, token: None, next_id: 1 };
        r.reconnect()?;
        Ok(r)
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    fn reconnect(&mut self) -> std::io::Result<()> {
        self.conn = None;
        let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, format!("cannot resolve {}", self.addr));
        for sa in self.addr.to_socket_addrs()? {
            match TcpStream::connect_timeout(&sa, Duration::from_millis(800)) {
                Ok(s) => {
                    // Refresh on reconnect, since a restarted app rotates the token.
                    self.token = if sa.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST) {
                        match control_token::read(sa.port()) {
                            Ok(token) => Some(token),
                            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                            Err(e) => return Err(e),
                        }
                    } else {
                        None
                    };
                    s.set_nodelay(true).ok();
                    // The app answers within 60 s (its own timeout); leave headroom.
                    s.set_read_timeout(Some(Duration::from_secs(90))).ok();
                    let read = s.try_clone()?;
                    self.conn = Some((BufReader::new(read), s));
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn prepare_connection(&mut self) -> std::io::Result<()> {
        if let Some((reader, writer)) = self.conn.take() {
            writer.set_nonblocking(true)?;
            let probe = writer.peek(&mut [0]);
            writer.set_nonblocking(false)?;
            let live = match probe {
                Ok(0) => false,
                Ok(_) => true,
                Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
            };
            if live {
                self.conn = Some((reader, writer));
            }
        }
        if self.conn.is_none() {
            self.reconnect()?;
        }
        Ok(())
    }

    fn roundtrip(&mut self, line: &str) -> std::io::Result<String> {
        let Some((reader, writer)) = self.conn.as_mut() else {
            return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "not connected"));
        };
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        let mut reply = String::new();
        if reader.read_line(&mut reply)? == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "control channel closed"));
        }
        Ok(reply)
    }
}

fn connection_addr(addr: &str, allow_remote: bool) -> io::Result<String> {
    if allow_remote {
        return Ok(addr.to_owned());
    }
    // Resolve localhost ourselves so neither this connection nor a reconnect depends on DNS.
    let local = addr.rsplit_once(':').and_then(|(host, port)| {
        if host.eq_ignore_ascii_case("localhost") {
            port.parse::<u16>().ok().map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        } else {
            addr.parse::<SocketAddr>().ok().filter(|socket| socket.ip().is_loopback())
        }
    });
    local.map(|socket| socket.to_string()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "expected a loopback control address (use --allow-remote for other hosts)")
    })
}

impl Backend for Remote {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        if let Err(e) = self.prepare_connection() {
            self.conn = None;
            return Err(format!("Lantern Design app at {} is not reachable: {e}; nothing was sent", self.addr));
        }
        let mut request = json!({"id": id, "method": method, "params": params});
        if let Some(token) = &self.token {
            request["token"] = json!(token);
        }
        let line = request.to_string();
        let reply = match self.roundtrip(&line) {
            Ok(r) => r,
            Err(e) => {
                self.conn = None;
                return Err(format!("Lantern Design app at {}: {e}; operation may have completed; inspect state before retrying", self.addr));
            }
        };
        let v: Value = serde_json::from_str(reply.trim()).map_err(|e| format!("bad reply from app: {e}"))?;
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string())
        }
    }

    fn has_ui(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        format!("connected to the Lantern Design app at {}", self.addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn control_connections_require_loopback_unless_opted_in() {
        for (addr, expected) in [("127.0.0.2:7979", "127.0.0.2:7979"), ("[::1]:7979", "[::1]:7979"), ("LOCALHOST:7979", "127.0.0.1:7979")] {
            assert_eq!(connection_addr(addr, false).unwrap(), expected);
        }
        for addr in ["192.0.2.1:7979", "[2001:db8::1]:7979", "example.invalid:7979", "0.0.0.0:7979", "localhost:bad"] {
            assert!(connection_addr(addr, false).is_err(), "{addr}");
            assert_eq!(connection_addr(addr, true).unwrap(), addr);
        }
    }

    fn closed_remote() -> (Remote, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut remote = Remote::connect(&addr).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let server = std::thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "document.inspect");
            writeln!(stream, "{}", json!({"id": request["id"], "ok": true, "result": null})).unwrap();
            stream.shutdown(std::net::Shutdown::Both).unwrap();
            drop(listener);
        });
        assert_eq!(remote.call("document.inspect", json!({})), Ok(Value::Null));
        server.join().unwrap();
        let stream = &remote.conn.as_ref().unwrap().1;
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(stream.peek(&mut [0]).unwrap(), 0, "FIN must be observable before the next call");
        (remote, addr)
    }

    #[test]
    fn remote_executes_once_when_app_restarts_between_calls() {
        let (mut remote, addr) = closed_remote();
        let listener = TcpListener::bind(&addr).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            return 0;
                        }
                        std::thread::yield_now();
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            // The listener polls accept, and accepted sockets can inherit its nonblocking mode. The
            // connection blocks with timeouts while waiting for its requests.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut applied = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["method"].as_str().unwrap() {
                    "engine.execute" => {
                        assert_eq!(request["params"]["command"], "frame.create");
                        applied += 1;
                    }
                    "document.inspect" => {}
                    method => panic!("unexpected method: {method}"),
                }
                writeln!(stream, "{}", json!({"id": request["id"], "ok": true, "result": {"applied": applied}})).unwrap();
                if request["method"] == "document.inspect" {
                    return applied;
                }
            }
        });

        let result = remote.call("engine.execute", json!({"command": "frame.create", "params": {"rect": [0, 0, 100, 100]}}));
        let inspected = match &result {
            Ok(_) => remote.call("document.inspect", json!({})),
            Err(_) => Err("edit failed".to_string()),
        };
        let applied = server.join().unwrap();

        assert_eq!(result, Ok(json!({"applied": 1})), "the first edit after restart must succeed");
        assert_eq!(inspected, Ok(json!({"applied": 1})));
        assert_eq!(applied, 1);
    }

    #[test]
    fn remote_reports_nothing_sent_when_reconnect_has_no_listener() {
        let (mut remote, _addr) = closed_remote();

        let error = remote.call("engine.execute", json!({"command": "frame.create", "params": {}})).unwrap_err();

        assert!(error.contains("not reachable"), "{error}");
        assert!(error.contains("nothing was sent"), "{error}");
        assert!(!error.contains("operation may have completed"), "{error}");
    }

    #[test]
    fn remote_does_not_replay_when_reply_is_lost() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let first = {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "engine.execute");
                assert_eq!(request["params"]["command"], "frame.create");
                request
            };
            let mut applied = 1;
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let request: Value = serde_json::from_str(&line).unwrap();
                if request == first {
                    applied += 1;
                    writeln!(stream, "{}", json!({"id": request["id"], "ok": true, "result": {"applied": applied}})).unwrap();
                } else {
                    assert_eq!(request, json!({"id": 2, "method": "document.inspect", "params": {}}));
                    writeln!(stream, "{}", json!({"id": request["id"], "ok": true, "result": {"applied": applied}})).unwrap();
                    return applied;
                }
            }
        });
        let mut remote = Remote::connect(&addr).unwrap();

        let result = remote.call("engine.execute", json!({"command": "frame.create", "params": {"rect": [0, 0, 100, 100]}}));
        let next = remote.call("document.inspect", json!({}));
        let applied = server.join().unwrap();

        assert_eq!(applied, 1, "lost reply must not replay the applied edit; client returned {result:?}");
        assert!(result.unwrap_err().contains("operation may have completed"), "lost reply must report an uncertain outcome");
        assert_eq!(next, Ok(json!({"applied": 1})), "the next explicit request must reconnect successfully");
    }
}
