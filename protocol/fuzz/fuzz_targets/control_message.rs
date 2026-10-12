//! Any input that decodes must re-encode to an equivalent message
//! (decode ∘ encode is the identity on the decoded value).
#![no_main]
use libfuzzer_sys::fuzz_target;
use nqx_proto::ControlMessage;

fuzz_target!(|data: &[u8]| {
    if let Ok(msg) = ControlMessage::decode(data) {
        let re = msg.encode().expect("a decoded message must be encodable");
        let again = ControlMessage::decode(&re).expect("re-encoded message must decode");
        assert_eq!(msg, again);
    }
});
