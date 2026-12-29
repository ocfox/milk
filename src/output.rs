use crate::error::MilkError;
use std::io::Write;
use std::path::Path;

pub fn save_to_file<P: AsRef<Path>>(path: P, bytes: &[u8]) -> Result<(), MilkError> {
    std::fs::write(path, bytes)?;
    Ok(())
}

pub fn write_to_stdout(bytes: &[u8]) -> Result<(), MilkError> {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    handle.write_all(bytes)?;
    handle.flush()?;
    Ok(())
}
