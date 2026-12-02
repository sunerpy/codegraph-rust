//! Handing a session over once [`McpServer::run_until_adoption`] adopted a
//! project.
//!
//! That loop answers the client's `initialize` itself and stops once the
//! client names an indexed project. The server that takes the session over,
//! the rmcp handler in this process or the project's daemon through the
//! proxy, opens a lifecycle of its own and waits for an `initialize`, which a
//! client sends only once. [`AnsweredHandshake`] keeps that request as the
//! client sent it, with the `notifications/initialized` that followed it, and
//! [`AnsweredHandshake::hand_over`] puts both in front of the rest of the
//! input and drops the new server's reply to that `initialize`: the client
//! was answered already.
//!
//! [`McpServer::run_until_adoption`]: crate::McpServer::run_until_adoption

use std::io::{self, BufRead, Cursor, Read, Write};

use serde_json::Value;

/// The `initialize` handshake [`crate::McpServer::run_until_adoption`]
/// answered before it adopted a project, line for line as the client sent it.
#[derive(Debug, Default)]
pub struct AnsweredHandshake {
    /// The `initialize` request line and its id. A later `initialize`
    /// replaces it.
    initialize: Option<(String, Value)>,
    /// The initialized notification that followed that request.
    initialized: Option<String>,
}

impl AnsweredHandshake {
    /// Keep `line`, an `initialize` request with `id` that the loop answered.
    pub(crate) fn record_initialize(&mut self, line: &str, id: Value) {
        self.initialize = Some((line.to_owned(), id));
        self.initialized = None;
    }

    /// Keep `line`, the client's initialized notification, when it follows a
    /// kept `initialize`.
    pub(crate) fn record_initialized(&mut self, line: &str) {
        if self.initialize.is_some() {
            self.initialized = Some(line.to_owned());
        }
    }

    /// The input and output of the server that takes the session over:
    /// `reader` with the kept lines in front, and `writer` without that
    /// server's reply to the kept `initialize`. With no `initialize` kept,
    /// both are unchanged.
    pub fn hand_over<R: BufRead, W: Write>(
        self,
        reader: R,
        writer: W,
    ) -> (io::Chain<Cursor<Vec<u8>>, R>, WithoutReplyTo<W>) {
        let mut replay = Vec::new();
        let mut pending = None;
        if let Some((line, id)) = self.initialize {
            push_line(&mut replay, &line);
            if let Some(line) = self.initialized {
                push_line(&mut replay, &line);
            }
            pending = Some(id);
        }
        let writer = WithoutReplyTo {
            inner: writer,
            pending,
            line: Vec::new(),
        };
        (Cursor::new(replay).chain(reader), writer)
    }
}

/// `line`, ended by a newline, appended to `out`.
fn push_line(out: &mut Vec<u8>, line: &str) {
    out.extend_from_slice(line.as_bytes());
    if !line.ends_with('\n') {
        out.push(b'\n');
    }
}

/// A writer that drops one JSON-RPC reply, the first one to a given id, and
/// passes every other line through unchanged.
///
/// Until that reply has come, output is held a line at a time, so a reply
/// written in pieces is still recognised; after it, every write goes straight
/// through. An error of the inner writer is returned as it is, so
/// [`crate::output_reader_gone`] still recognises a host that stopped reading.
pub struct WithoutReplyTo<W> {
    inner: W,
    /// The id whose reply is still to be dropped.
    pending: Option<Value>,
    /// Output not written yet: a line not finished while `pending` is set.
    line: Vec<u8>,
}

impl<W: Write> WithoutReplyTo<W> {
    /// Write each finished held line except the reply to `pending`; once that
    /// reply is dropped, every held byte.
    fn release(&mut self) -> io::Result<()> {
        while let Some(id) = &self.pending {
            let Some(end) = self.line.iter().position(|&byte| byte == b'\n') else {
                return Ok(());
            };
            if is_reply_to(&self.line[..end], id) {
                self.pending = None;
            } else {
                self.inner.write_all(&self.line[..=end])?;
            }
            self.line.drain(..=end);
        }
        if !self.line.is_empty() {
            self.inner.write_all(&self.line)?;
            self.line.clear();
        }
        Ok(())
    }
}

impl<W: Write> Write for WithoutReplyTo<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pending.is_none() && self.line.is_empty() {
            return self.inner.write(buf);
        }
        self.line.extend_from_slice(buf);
        self.release()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Whether `line` is a JSON-RPC reply, a result or an error, to `id`.
fn is_reply_to(line: &[u8], id: &Value) -> bool {
    serde_json::from_slice::<Value>(line).is_ok_and(|message| {
        message.get("method").is_none()
            && (message.get("result").is_some() || message.get("error").is_some())
            && message.get("id") == Some(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    fn kept(initialized: bool) -> AnsweredHandshake {
        let mut handshake = AnsweredHandshake::default();
        handshake.record_initialize(&format!("{INITIALIZE}\n"), json!(1));
        if initialized {
            handshake.record_initialized(INITIALIZED);
        }
        handshake
    }

    /// What the next server reads after `handshake` was handed over in front
    /// of `rest`.
    fn input_after(handshake: AnsweredHandshake, rest: &str) -> String {
        let (mut reader, _) =
            handshake.hand_over(Cursor::new(rest.as_bytes().to_vec()), Vec::new());
        let mut input = String::new();
        reader.read_to_string(&mut input).unwrap();
        input
    }

    /// What reaches the client when the next server writes `pieces`, each
    /// followed by a flush.
    fn output_after(handshake: AnsweredHandshake, pieces: &[&[u8]]) -> String {
        let (_, mut writer) = handshake.hand_over(io::empty(), Vec::new());
        for piece in pieces {
            writer.write_all(piece).unwrap();
            writer.flush().unwrap();
        }
        String::from_utf8(writer.inner).unwrap()
    }

    #[test]
    fn the_kept_lines_are_read_before_the_rest_of_the_input() {
        assert_eq!(
            input_after(kept(true), "{\"id\":2}\n"),
            format!("{INITIALIZE}\n{INITIALIZED}\n{{\"id\":2}}\n")
        );
        assert_eq!(input_after(kept(false), ""), format!("{INITIALIZE}\n"));
    }

    #[test]
    fn an_initialized_notification_is_kept_only_after_an_initialize() {
        let mut handshake = AnsweredHandshake::default();
        handshake.record_initialized(INITIALIZED);
        assert_eq!(input_after(handshake, "rest\n"), "rest\n");

        // A later `initialize` replaces the kept one and the notification
        // that followed it.
        let mut handshake = kept(true);
        let again = r#"{"jsonrpc":"2.0","id":"b","method":"initialize"}"#;
        handshake.record_initialize(again, json!("b"));
        assert_eq!(input_after(handshake, ""), format!("{again}\n"));
    }

    #[test]
    fn with_no_initialize_kept_input_and_output_are_unchanged() {
        let line = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n";
        assert_eq!(input_after(AnsweredHandshake::default(), line), line);
        assert_eq!(
            output_after(AnsweredHandshake::default(), &[line.as_bytes()]),
            line
        );
    }

    #[test]
    fn only_the_first_reply_to_the_kept_initialize_is_dropped() {
        let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"roots/list\"}\n";
        let other = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n";
        let reply = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"x\"}}\n";
        let error = "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"message\":\"m\"}}\n";
        let text = "not json\n";
        let all = [request, other, text, reply, reply, error].concat();
        assert_eq!(
            output_after(kept(false), &[all.as_bytes()]),
            [request, other, text, reply, error].concat()
        );
        // An error reply is the reply too.
        assert_eq!(
            output_after(kept(false), &[error.as_bytes(), other.as_bytes()]),
            other
        );
    }

    #[test]
    fn a_reply_written_in_pieces_is_still_dropped() {
        let reply = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"x\"}}\n";
        let next = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n";
        let all = [reply, next].concat();
        let pieces: Vec<&[u8]> = all.as_bytes().chunks(3).collect();
        assert_eq!(output_after(kept(true), &pieces), next);
        // The way `writeln!` writes a line: its text, then the newline.
        let line = reply.trim_end().as_bytes();
        assert_eq!(
            output_after(kept(true), &[line, b"\n", next.as_bytes()]),
            next
        );
    }

    /// A writer whose reader went away.
    struct Gone;

    impl Write for Gone {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_write_error_reaches_the_caller_as_it_is() {
        for handshake in [kept(false), AnsweredHandshake::default()] {
            let (_, mut writer) = handshake.hand_over(io::empty(), Gone);
            let error =
                writeln!(writer, "{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}").unwrap_err();
            assert!(crate::output_reader_gone(&error), "{error:?}");
        }
    }
}
