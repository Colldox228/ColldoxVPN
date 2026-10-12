//! Runs the shared cross-language vectors in tests/vectors/netadapt.

use nyqorix_netadapt::{diagnose, CandidateKey, ProbeReport, Verdict};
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
