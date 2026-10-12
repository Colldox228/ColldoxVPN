//! IP header parsing and ICMP Packet-Too-Big generation on arbitrary packets.
#![no_main]
use libfuzzer_sys::fuzz_target;
use nqx_proto::ip;

fuzz_target!(|data: &[u8]| {
    let _ = nqx_proto::parse_datagram(data);
    if let Ok(info) = ip::parse(data) {
        assert_eq!(info.total_len, data.len());
        let from = info.dst;
        if let Some(icmp) = ip::packet_too_big(data, &info, 1280, from) {
            let pi = ip::parse(&icmp).expect("generated ICMP must be a valid IP packet");
            assert_eq!(pi.dst, info.src);
            assert!(icmp.len() <= 1280);
        }
    }
});
