//! The JSON one obligation and one diagnostic look like, in one place.
//!
//! Written here rather than in `deed-cli` so that a second caller (the wasm
//! surface, see #587) reads the same shape rather than inventing a third one.
//! `deed-cli`'s own JSON output is this function, called and written to
//! stdout; nothing about the shape lives twice.

use deed_diagnostics::{SourceMap, json_string, render_json};

use crate::{Checked, ObligationReport};

/// One JSON object a line: every diagnostic from every file in `checks`, and
/// every obligation too when `obligations` is set.
///
/// The same two `kind`s `deed check --format json` has always written:
/// `"diagnostic"` and `"obligation"`. A caller wanting only one file's worth
/// passes a slice of one `Checked`.
pub fn json_report(sources: &SourceMap, checks: &[Checked], obligations: bool) -> String {
    let mut out = String::new();

    for checked in checks {
        for diagnostic in &checked.diagnostics {
            out.push_str(&format!(
                "{{\"kind\":\"diagnostic\",\"diagnostic\":{}}}\n",
                render_json(sources, diagnostic)
            ));
        }
    }

    if obligations {
        for checked in checks {
            let file = sources.file(checked.file);
            for ObligationReport {
                tier,
                span,
                subject,
                reason,
            } in &checked.obligations
            {
                let location = file.location(span.start);
                let reason = match reason {
                    Some(reason) => format!("\"{}\"", reason.text()),
                    None => "null".to_string(),
                };
                out.push_str(&format!(
                    "{{\"kind\":\"obligation\",\"tier\":\"{}\",\"file\":{},\"line\":{},\"column\":{},\"subject\":{},\"reason\":{}}}\n",
                    tier.name(),
                    json_string(file.name()),
                    location.line,
                    location.column,
                    json_string(subject),
                    reason
                ));
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::json_report;
    use deed_diagnostics::SourceMap;

    /// File names and subjects are strings from the user's tree; they have to
    /// be escaped like every other JSON string.
    #[test]
    fn a_quoted_file_name_does_not_break_the_obligation_report() {
        let mut sources = SourceMap::new();
        let name = "weird\"name.deed";
        let file = sources.add(
            name,
            "module a\n\ntype P = Int where value > 0\n\nfn f(n: Int) -> P { n }\n",
        );
        let checks = crate::check_all(&sources, &[file]);
        let text = json_report(&sources, &checks, true);
        let line = text
            .lines()
            .find(|line| line.contains("\"kind\":\"obligation\""))
            .expect("the function has a refinement obligation");
        assert!(
            line.contains("\"file\":\"weird\\\"name.deed\""),
            "the quote in the file name is escaped: {line}"
        );
        assert!(line.ends_with('}'), "{line}");
    }
}
