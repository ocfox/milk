use std::fmt;
use std::io;

#[derive(Debug)]
pub enum MilkError {
    WaylandConnect(String),
    MissingGlobal(&'static str),
    OutputNotFound(String),
    CaptureFailed(String),
    UnsupportedFormat(u32),
    InvalidGeometry(String),
    InvalidArgument(String),
    Io(io::Error),
    Syscall(rustix::io::Errno),
    Encode(String),
    Clipboard(String),
    NoOutputSpecified,
    Cancelled,
}

impl fmt::Display for MilkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WaylandConnect(msg) => write!(f, "wayland connection failed: {msg}"),
            Self::MissingGlobal(name) => write!(f, "compositor missing required global: {name}"),
            Self::OutputNotFound(name) => write!(f, "output not found: {name}"),
            Self::CaptureFailed(msg) => write!(f, "capture failed: {msg}"),
            Self::UnsupportedFormat(fourcc) => write!(f, "unsupported pixel format: {fourcc:#010x}"),
            Self::InvalidGeometry(msg) => write!(f, "invalid geometry: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Syscall(err) => write!(f, "syscall error: {err}"),
            Self::Encode(msg) => write!(f, "encode failed: {msg}"),
            Self::Clipboard(msg) => write!(f, "clipboard error: {msg}"),
            Self::NoOutputSpecified => {
                write!(f, "no output specified (pass a path, '-', '--stdout', or '--copy')")
            }
            Self::Cancelled => write!(f, "selection cancelled"),
        }
    }
}

impl std::error::Error for MilkError {}

impl From<io::Error> for MilkError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rustix::io::Errno> for MilkError {
    fn from(err: rustix::io::Errno) -> Self {
        Self::Syscall(err)
    }
}
