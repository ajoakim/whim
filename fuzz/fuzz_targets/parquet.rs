#![no_main]

use libfuzzer_sys::fuzz_target;
use std::sync::Arc;
use whim::source::{SourceError, TextSource};

struct BytesSource(Vec<u8>);

impl TextSource for BytesSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn version(&self) -> u64 {
        0
    }

    fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        let end = start
            .checked_add(buf.len() as u64)
            .ok_or(SourceError::Changed)?;
        if end > self.len() {
            return Err(SourceError::Changed);
        }
        let start = start as usize;
        buf.copy_from_slice(&self.0[start..start + buf.len()]);
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    let _ = whim::table::parse_parquet_source(Arc::new(BytesSource(data.to_vec())));
});
