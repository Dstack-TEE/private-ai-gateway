//! Verification transcript: check vocabulary, verdict logic, rendering.
//!
//! Honesty rules: `skip` is never treated as `pass`, but only a `fail` blocks
//! the VERIFIED verdict; the verdict line states how many checks were skipped
//! and why. `info` lines record observations (the §9.3 rewrite note) and
//! never count either way. Every line carries its spec section citation
//! (`spec/aci.md` §9).

use serde::Serialize;
use serde_json::{json, Value};

use crate::{print_json, safe, write_stdout};

/// One entry in the fixed check vocabulary (id, spec citation, title).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CheckDef {
    pub id: &'static str,
    pub section: &'static str,
    pub title: &'static str,
}

const fn def(id: &'static str, section: &'static str, title: &'static str) -> CheckDef {
    CheckDef { id, section, title }
}

pub const ID_1: CheckDef = def(
    "id-1",
    "9.1(1)",
    "hardware quote verifies to TEE vendor root and binds report_data (dstack tdx policy)",
);
pub const ID_2: CheckDef = def(
    "id-2",
    "9.1(2)",
    "binding chain: keyset JCS -> digest -> statement for our nonce -> report_data",
);
pub const ID_3: CheckDef = def("id-3", "9.1(3)", "keyset not expired (now < not_after)");
pub const ID_4: CheckDef = def(
    "id-4",
    "9.1(4)",
    "source provenance connects workload to public code (dstack compose policy)",
);
pub const ID_5: CheckDef = def(
    "id-5",
    "9.1(5)",
    "private-key custody and subject per policy",
);
pub const ID_6: CheckDef = def(
    "id-6",
    "9.1(6)",
    "the channel actually used is bound to the attested keyset (TLS SPKI or E2EE key)",
);
pub const RECEIPT_1: CheckDef = def(
    "receipt-1",
    "9.3(1)",
    "document signature (JCS, minus signature member) under attested receipt key",
);
pub const RECEIPT_2: CheckDef = def(
    "receipt-2",
    "9.3(2)",
    "document workload_keyset_digest matches established digest",
);
pub const RECEIPT_3: CheckDef = def(
    "receipt-3",
    "9.3(3)",
    "request.received body_hash matches sent bytes",
);
pub const RECEIPT_4: CheckDef = def(
    "receipt-4",
    "9.3(4)",
    "response.returned body_hash matches received wire bytes",
);
/// The §9.3 rewrite note — informational, not one of the four checks:
/// differing `request.forwarded`/`request.received` hashes are the rewrite,
/// and whether a rewrite is acceptable is local policy.
pub const RECEIPT_NOTE: CheckDef = def(
    "receipt-note",
    "9.3",
    "service-side rewrite: request.forwarded differs from request.received",
);
pub const UPSTREAM_1: CheckDef = def(
    "upstream-1",
    "9.3(5)",
    "upstream.verified result is verified and cites a session",
);
pub const UPSTREAM_2: CheckDef = def(
    "upstream-2",
    "9.2(1-2), 9.3(6)",
    "cited session: document hashes to the id, served_at in window, evidence digest",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Fail,
    Skip,
    /// A recorded observation, not a check: never a pass, never blocks.
    Info,
}

impl Status {
    fn marker(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
            Status::Info => "INFO",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    #[serde(flatten)]
    pub def: CheckDef,
    pub status: Status,
    pub detail: String,
    /// A passed check's caveat, which `detail` also states; JSON readers get
    /// it as its own field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Short clause naming why a skipped check was skipped; surfaced in the
    /// verdict line (`detail` carries the full reason).
    #[serde(skip)]
    pub skip_reason: Option<String>,
    /// `--explain` material: the exact computed inputs/digests for the
    /// check, present only when `--explain` asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explain: Option<String>,
}

#[derive(Debug, Default)]
pub struct Transcript {
    pub checks: Vec<Check>,
    pub workload_keyset_digest: Option<String>,
}

impl Transcript {
    pub fn pass(&mut self, def: CheckDef, detail: impl Into<String>) {
        self.push(def, Status::Pass, detail.into(), None);
    }

    pub fn fail(&mut self, def: CheckDef, detail: impl Into<String>) {
        self.push(def, Status::Fail, detail.into(), None);
    }

    pub fn skip(&mut self, def: CheckDef, detail: impl Into<String>, short: impl Into<String>) {
        self.push(def, Status::Skip, detail.into(), Some(short.into()));
    }

    pub fn info(&mut self, def: CheckDef, detail: impl Into<String>) {
        self.push(def, Status::Info, detail.into(), None);
    }

    fn push(&mut self, def: CheckDef, status: Status, detail: String, skip_reason: Option<String>) {
        self.checks.push(Check {
            def,
            status,
            detail,
            skip_reason,
            warning: None,
            explain: None,
        });
    }

    /// Attach a warning to the most recently pushed check.
    pub fn warn(&mut self, text: impl Into<String>) {
        if let Some(check) = self.checks.last_mut() {
            check.warning = Some(text.into());
        }
    }

    /// Attach `--explain` material to the most recently pushed check.
    pub fn explain(&mut self, text: impl Into<String>) {
        if let Some(check) = self.checks.last_mut() {
            check.explain = Some(text.into());
        }
    }

    pub fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    /// VERIFIED: at least one check, none failed, and the hardware root of
    /// trust passed where present. The exit code and the JSON `verified` field
    /// both report this, so all three signals agree.
    pub fn verified(&self) -> bool {
        self.no_fails() && self.root_of_trust_ok()
    }

    /// At least one check and none failed. Skips never count as passes; the
    /// hardware root is judged separately (root_of_trust_ok) so the verdict can
    /// distinguish a failure from a merely-PARTIAL run.
    fn no_fails(&self) -> bool {
        !self.checks.is_empty() && self.count(Status::Fail) == 0
    }

    /// True unless id-1 (the hardware root) is present but did not pass — an
    /// offline audit or browser leaves it a skip, which is PARTIAL, not
    /// VERIFIED. A receipt-only transcript has no id-1 and is unaffected.
    fn root_of_trust_ok(&self) -> bool {
        self.checks
            .iter()
            .find(|c| c.def.id == "id-1")
            .is_none_or(|c| c.status == Status::Pass)
    }

    pub fn verdict_line(&self) -> String {
        let passed = self.count(Status::Pass);
        let failed = self.count(Status::Fail);
        let skipped = self.count(Status::Skip);
        let mut reasons: Vec<&str> = Vec::new();
        for check in &self.checks {
            if let Some(reason) = check.skip_reason.as_deref() {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
        }
        let skip_clause = if skipped > 0 {
            format!(", {skipped} skipped: {}", safe(&reasons.join(", ")))
        } else {
            String::new()
        };
        if !self.no_fails() {
            format!("NOT VERIFIED ({passed} pass, {failed} failed{skip_clause})")
        } else if !self.root_of_trust_ok() {
            format!("PARTIAL — hardware root not verified ({passed} pass{skip_clause})")
        } else {
            format!("VERIFIED ({passed} pass{skip_clause})")
        }
    }

    /// Aligned one-line-per-check rendering, verdict line last. Each check's
    /// `--explain` material follows it indented.
    pub fn render_human(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            out.push_str(&format!(
                "{:<4}  {:<12} {} [{}]",
                check.status.marker(),
                check.def.id,
                check.def.title,
                check.def.section
            ));
            if !check.detail.is_empty() {
                out.push_str(" — ");
                out.push_str(&safe(&check.detail));
            }
            out.push('\n');
            if let Some(explain) = &check.explain {
                for line in explain.lines() {
                    out.push_str("        | ");
                    out.push_str(&safe(line));
                    out.push('\n');
                }
            }
        }
        out.push_str(&self.verdict_line());
        out.push('\n');
        out
    }

    /// Print the transcript to stdout — pretty JSON or the human rendering —
    /// and return the subcommand exit code (0 iff VERIFIED).
    pub fn print(&self, json: bool) -> Result<i32, String> {
        if json {
            print_json(&self.to_json())?;
        } else {
            write_stdout(self.render_human().as_bytes())?;
        }
        Ok(if self.verified() { 0 } else { 1 })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "checks": self.checks,
            "verdict": {
                "verified": self.verified(),
                "passed": self.count(Status::Pass),
                "failed": self.count(Status::Fail),
                "skipped": self.count(Status::Skip),
                "workload_keyset_digest": self.workload_keyset_digest,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_pass_is_verified() {
        let mut t = Transcript::default();
        t.pass(ID_2, "ok");
        t.pass(ID_3, "ok");
        assert!(t.verified());
        assert_eq!(t.verdict_line(), "VERIFIED (2 pass)");
    }

    #[test]
    fn i_1_pass_is_fully_verified() {
        // The online path (verify/chat/serve) passes id-1; the headline, exit
        // code, and JSON must all read VERIFIED — PARTIAL is unreachable here.
        let mut t = Transcript::default();
        t.pass(ID_1, "quote verified to vendor root");
        t.pass(ID_2, "ok");
        assert!(t.verified());
        assert!(t.verdict_line().starts_with("VERIFIED"));
        assert_eq!(t.to_json()["verdict"]["verified"], Value::Bool(true));
    }

    #[test]
    fn skip_is_never_treated_as_pass() {
        let mut t = Transcript::default();
        t.pass(ID_2, "ok");
        t.skip(ID_1, "quote collateral offline", "quote collateral offline");
        t.skip(
            ID_5,
            "no custody policy configured",
            "no custody policy configured",
        );
        // id-1 skipped: no failure, but not fully verified — PARTIAL, and the
        // exit code / JSON `verified` agree by gating on the same predicate.
        assert!(!t.verified());
        assert_eq!(t.count(Status::Pass), 1);
        assert_eq!(
            t.verdict_line(),
            "PARTIAL — hardware root not verified (1 pass, 2 skipped: quote collateral offline, no custody policy configured)"
        );
    }

    #[test]
    fn human_transcript_sanitizes_server_detail_without_changing_json() {
        let mut transcript = Transcript::default();
        transcript.fail(ID_2, "bad\u{1b}[31m\u{202e}text\n[PASS] forged\tfield");
        transcript.explain("source\n[PASS] forged\texplanation");
        let json = transcript.to_json();
        assert_eq!(
            json["checks"][0]["detail"],
            "bad\u{1b}[31m\u{202e}text\n[PASS] forged\tfield"
        );
        assert_eq!(
            json["checks"][0]["explain"],
            "source\n[PASS] forged\texplanation"
        );
        let human = transcript.render_human();
        assert!(!human.contains('\u{1b}'));
        assert!(!human.contains('\u{202e}'));
        let lines: Vec<_> = human.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("text [PASS] forged field"));
        assert_eq!(lines[1], "        | source");
        assert_eq!(lines[2], "        | [PASS] forged explanation");
    }

    #[test]
    fn warning_is_its_own_json_field_and_leaves_the_human_transcript_alone() {
        let transcript = |warned: bool| {
            let mut transcript = Transcript::default();
            transcript.pass(ID_1, "WARNING: TCB status OutOfDate requires attention");
            if warned {
                transcript.warn("TCB status OutOfDate requires attention");
            }
            transcript.pass(ID_2, "ok");
            transcript
        };
        let json = transcript(true).to_json();
        assert_eq!(
            json["checks"][0]["warning"],
            "TCB status OutOfDate requires attention"
        );
        assert!(json["checks"][1].get("warning").is_none());
        assert!(transcript(false).to_json()["checks"][0]
            .get("warning")
            .is_none());
        assert_eq!(
            transcript(true).render_human(),
            transcript(false).render_human()
        );
    }

    #[test]
    fn empty_transcript_is_not_verified() {
        assert!(!Transcript::default().verified());
    }

    #[test]
    fn info_lines_count_neither_way() {
        let mut t = Transcript::default();
        t.pass(RECEIPT_1, "ok");
        t.info(
            RECEIPT_NOTE,
            "request.forwarded differs from request.received",
        );
        assert!(t.verified());
        assert_eq!(t.count(Status::Pass), 1);
        assert_eq!(t.verdict_line(), "VERIFIED (1 pass)");
        assert!(t.render_human().contains("INFO  receipt-note"));
        assert_eq!(t.to_json()["checks"][1]["status"], "info");
    }
}
