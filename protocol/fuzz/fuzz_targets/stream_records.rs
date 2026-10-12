//! Feeds arbitrary bytes through the incremental stream decoder exactly as the
//! TLS/TCP binding does, checking that consumption is always bounded.
#![no_main]
use libfuzzer_sys::fuzz_target;
use nqx_proto::{decode_record, Binding};

fuzz_target!(|data: &[u8]| {
    for binding in [Binding::Stream, Binding::Quic] {
        let mut off = 0;
        while off < data.len() {
            match decode_record(&data[off..], binding) {
                Ok(Some((_, used))) => {
                    assert!(used >= 4 && off + used <= data.len());
                    off += used;
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
});
