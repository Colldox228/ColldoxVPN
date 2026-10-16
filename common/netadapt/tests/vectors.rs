//! Runs the shared cross-language vectors in tests/vectors/netadapt.

use nyqorix_netadapt::{diagnose, CandidateKey, FailureKind, ProbeReport, Scope, Verdict};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    report: ProbeReport,
    verdict: Verdict,
    recommendation: Option<CandidateKey>,
}

#[derive(Deserialize)]
struct File {
    cases: Vec<Case>,
}

#[test]
fn diagnose_vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/netadapt/diagnose.json"
    );
    let file: File = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(file.cases.len() >= 10);
    for c in file.cases {
        let d = diagnose(&c.report);
        assert_eq!(d.verdict, c.verdict, "case '{}'", c.name);
        assert_eq!(d.recommendation, c.recommendation, "case '{}'", c.name);
    }
}

#[derive(Deserialize)]
struct FailureCase {
    identifier: String,
    kind: FailureKind,
    scope: Scope,
    permanent: bool,
}

#[derive(Deserialize)]
struct FailureFile {
    cases: Vec<FailureCase>,
}

#[test]
fn failure_identifier_vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/netadapt/failures.json"
    );
    let file: FailureFile = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(file.cases.len() >= 30);
    for c in &file.cases {
        let k = FailureKind::from_identifier(&c.identifier);
        assert_eq!(k, c.kind, "identifier '{}'", c.identifier);
        assert_eq!(k.scope(), c.scope, "identifier '{}'", c.identifier);
        assert_eq!(
            k.is_permanent(),
            c.permanent,
            "identifier '{}'",
            c.identifier
        );
    }
    // Every NQX error code maps to a deliberate kind: a new code must come
    // with a vector (and so with a decision about how clients react).
    for v in 0u16..=0x00ff {
        let code = nqx_proto::ErrorCode::from_u16(v);
        if matches!(code, nqx_proto::ErrorCode::Unknown(_))
            || code.retry_class() == nqx_proto::RetryClass::None
        {
            continue;
        }
        let case = file
            .cases
            .iter()
            .find(|c| c.identifier == code.name())
            .unwrap_or_else(|| panic!("NQX code {code} has no failure vector"));
        // Codes the protocol marks permanent must stop automatic retries.
        if code.retry_class() == nqx_proto::RetryClass::Permanent {
            assert!(
                case.permanent || case.kind == FailureKind::ProtocolError,
                "{code} is permanent in NQX but retried by clients"
            );
        }
    }
}
