//! What the two processes say to each other. The helper is not trusted: whatever it answers is checked.
use crate::images::Image;
use std::io::{self, Read, Write};

/// To be raised whenever anything in here changes its meaning.
const PROTOCOL: u32 = 1;
const HELLO: u32 = u32::from_le_bytes(*b"FXhi");
const REPLY: u32 = u32::from_le_bytes(*b"FXre");
/// Larger previews are not made.
pub const MAX_PX: u32 = 2048;

/// Exit codes of the helper.
pub const EXIT_DONE: u32 = 0;
pub const EXIT_IDLE: u32 = 60;
pub const EXIT_CONFUSED: u32 = 61;

/// What kind of file it is. The number goes over the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    /// Index into `VIDEOS`.
    Video(u8),
    #[cfg(test)]
    Test(u8),
}

/// Extensions and what Media Foundation calls these formats.
pub const VIDEOS: [(&str, &str); 17] = [
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mov", "video/quicktime"),
    ("3gp", "video/3gpp"),
    ("3g2", "video/3gpp2"),
    ("avi", "video/avi"),
    ("divx", "video/avi"),
    ("wmv", "video/x-ms-wmv"),
    ("asf", "video/x-ms-asf"),
    ("mkv", "video/x-matroska"),
    ("webm", "video/webm"),
    ("mpg", "video/mpeg"),
    ("mpeg", "video/mpeg"),
    ("mpe", "video/mpeg"),
    ("m2ts", "video/vnd.dlna.mpeg-tts"),
    ("mts", "video/vnd.dlna.mpeg-tts"),
    ("vob", "video/mpeg"),
];

impl Kind {
    pub fn of(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("pdf") {
            return Some(Self::Pdf);
        }
        let at = VIDEOS
            .iter()
            .position(|(e, _)| e.eq_ignore_ascii_case(ext))?;
        Some(Self::Video(at as u8))
    }
    fn code(self) -> u32 {
        match self {
            Self::Pdf => 1,
            Self::Video(at) => 0x100 | u32::from(at),
            #[cfg(test)]
            Self::Test(n) => 0x200 | u32::from(n),
        }
    }
    fn from_code(code: u32) -> Option<Self> {
        match (code >> 8, code as u8) {
            (0, 1) => Some(Self::Pdf),
            (1, at) if usize::from(at) < VIDEOS.len() => Some(Self::Video(at)),
            #[cfg(test)]
            (2, n) => Some(Self::Test(n)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub number: u32,
    pub kind: Kind,
    pub px: u32,
    /// Of the file, valid in the helper, which closes it.
    pub handle: u64,
}

/// Exactly this program, in this version, started by us just now.
fn greeting(nonce: u64) -> [u8; 40] {
    let mut out = [0; 40];
    out[..4].copy_from_slice(&HELLO.to_le_bytes());
    out[4..8].copy_from_slice(&PROTOCOL.to_le_bytes());
    out[8..16].copy_from_slice(&nonce.to_le_bytes());
    let version = env!("CARGO_PKG_VERSION").as_bytes();
    let len = version.len().min(24);
    out[16..16 + len].copy_from_slice(&version[..len]);
    out
}

pub fn send_greeting(to: &mut impl Write, nonce: u64) -> io::Result<()> {
    to.write_all(&greeting(nonce))
}

pub fn check_greeting(from: &mut impl Read, nonce: u64) -> io::Result<()> {
    let mut got = [0; 40];
    from.read_exact(&mut got)?;
    if got == greeting(nonce) {
        Ok(())
    } else {
        Err(confused())
    }
}

fn confused() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn number(from: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    from.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

impl Request {
    pub fn send(&self, to: &mut impl Write) -> io::Result<()> {
        let mut out = Vec::with_capacity(20);
        for n in [self.number, self.kind.code(), self.px] {
            out.extend(n.to_le_bytes());
        }
        out.extend(self.handle.to_le_bytes());
        to.write_all(&out)
    }
    /// `None` = the other side has gone.
    pub fn receive(from: &mut impl Read) -> io::Result<Option<Self>> {
        let first = match number(from) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                ) =>
            {
                return Ok(None);
            }
            other => other?,
        };
        let (kind, px) = (number(from)?, number(from)?);
        let mut handle = [0; 8];
        from.read_exact(&mut handle)?;
        Ok(Some(Self {
            number: first,
            kind: Kind::from_code(kind).ok_or_else(confused)?,
            px: if (1..=MAX_PX).contains(&px) {
                px
            } else {
                return Err(confused());
            },
            handle: u64::from_le_bytes(handle),
        }))
    }
}

pub fn send_reply(to: &mut impl Write, request: u32, image: Option<&Image>) -> io::Result<()> {
    let (width, height, pixels) =
        image.map_or((0, 0, &[][..]), |i| (i.width, i.height, &i.rgba[..]));
    let mut out = Vec::with_capacity(20 + pixels.len());
    for n in [REPLY, request, width, height, pixels.len() as u32] {
        out.extend(n.to_le_bytes());
    }
    out.extend(pixels);
    to.write_all(&out)
}

/// The next answer: number of the request, and the picture if there is one.
pub fn receive_reply(from: &mut impl Read) -> io::Result<(u32, Option<Image>)> {
    let head = [
        number(from)?,
        number(from)?,
        number(from)?,
        number(from)?,
        number(from)?,
    ];
    let [mark, request, width, height, len] = head;
    if mark != REPLY {
        return Err(confused());
    }
    if (width, height, len) == (0, 0, 0) {
        return Ok((request, None));
    }
    // Checked before anything is allocated.
    let sides = 1..=MAX_PX;
    if !sides.contains(&width) || !sides.contains(&height) || len != width * height * 4 {
        return Err(confused());
    }
    let mut rgba = vec![0; len as usize];
    from.read_exact(&mut rgba)?;
    // Premultiplied colours must not exceed their alpha, or they would glow.
    if rgba
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[0].max(p[1]).max(p[2]) > p[3])
    {
        return Err(confused());
    }
    Ok((
        request,
        Some(Image {
            width,
            height,
            rgba,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        for ext in ["pdf", "PDF", "mp4", "WebM", "vob"] {
            let request = Request {
                number: 7,
                kind: Kind::of(ext).unwrap(),
                px: 256,
                handle: 0x1234_5678_9abc,
            };
            let mut bytes = Vec::new();
            request.send(&mut bytes).unwrap();
            assert_eq!(Request::receive(&mut &bytes[..]).unwrap(), Some(request));
            assert!(Request::receive(&mut &bytes[..11]).is_err());
            for (at, value) in [(4, 99), (8, 0), (9, 0xFF)] {
                let mut bad = bytes.clone();
                bad[at] = value;
                if at == 8 {
                    bad[8..12].fill(0);
                }
                assert!(Request::receive(&mut &bad[..]).is_err(), "{at}");
            }
        }
        assert_eq!(Request::receive(&mut &[][..]).unwrap(), None);
        assert!(Kind::of("txt").is_none() && Kind::of("").is_none() && Kind::of("ts").is_none());
    }

    #[test]
    fn greetings() {
        let mut bytes = Vec::new();
        send_greeting(&mut bytes, 42).unwrap();
        check_greeting(&mut &bytes[..], 42).unwrap();
        assert!(check_greeting(&mut &bytes[..], 43).is_err());
        assert!(check_greeting(&mut &bytes[..39], 42).is_err());
        bytes[16] ^= 1;
        assert!(
            check_greeting(&mut &bytes[..], 42).is_err(),
            "another version"
        );
    }

    #[test]
    fn replies_are_checked() {
        let image = Image {
            width: 2,
            height: 1,
            rgba: vec![1, 2, 3, 255, 0, 0, 0, 0],
        };
        let mut good = Vec::new();
        send_reply(&mut good, 5, Some(&image)).unwrap();
        let (number, got) = receive_reply(&mut &good[..]).unwrap();
        assert_eq!((number, got.unwrap().rgba), (5, image.rgba.clone()));
        let mut none = Vec::new();
        send_reply(&mut none, 6, None).unwrap();
        assert!(matches!(receive_reply(&mut &none[..]), Ok((6, None))));

        let with = |at: usize, value: u32| {
            let mut bad = good.clone();
            bad[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
            bad
        };
        for bad in [
            with(0, 1),
            with(2, 0),
            with(2, 3),
            with(2, MAX_PX + 1),
            with(3, u32::MAX),
            with(4, 4),
            with(4, u32::MAX),
            // Colour without alpha.
            with(6, 0x0000_0001),
            good[..good.len() - 1].to_vec(),
            good[..10].to_vec(),
        ] {
            assert!(receive_reply(&mut &bad[..]).is_err(), "{bad:?}");
        }
    }
}
