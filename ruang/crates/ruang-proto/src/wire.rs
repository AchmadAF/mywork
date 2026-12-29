use std::io::{self, Read, Write};

use serde::{Serialize, de::DeserializeOwned};

/// The largest message either side accepts, so that a stream that isn't this
/// protocol can't make it allocate without bound.
pub const MAX_MESSAGE: usize = 64 << 20;

pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let body = postcard::to_stdvec(message).map_err(io::Error::other)?;
    if body.len() > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "message is too large"));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    // In one write, so that a pipe never wakes the reader for the length alone.
    writer.write_all(&frame)?;
    writer.flush()
}

/// Reads a message, or `None` when the stream ends between two messages.
pub fn read_message<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<Option<T>> {
    let mut len = [0; 4];
    let mut filled = 0;
    while filled < len.len() {
        match reader.read(&mut len[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a ruang message"));
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    postcard::from_bytes(&body)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientMessage, Request};

    #[test]
    fn messages_survive_the_trip() {
        let sent = [
            ClientMessage::Hello { version: 7 },
            ClientMessage::Request {
                id: 1,
                request: Request::Input { session: 2, data: b"ls\r".to_vec() },
            },
        ];
        let mut stream = Vec::new();
        for message in &sent {
            write_message(&mut stream, message).unwrap();
        }
        let mut reader = stream.as_slice();
        for message in sent {
            assert_eq!(read_message(&mut reader).unwrap(), Some(message));
        }
        assert_eq!(read_message::<ClientMessage>(&mut reader).unwrap(), None);
    }

    #[test]
    fn rejects_streams_that_are_not_the_protocol() {
        let mut text = &b"bash: ruangd: command not found\n"[..];
        assert!(read_message::<ClientMessage>(&mut text).is_err());
        let mut cut = &[9, 0, 0, 0, 1][..];
        assert!(read_message::<ClientMessage>(&mut cut).is_err());
    }
}
