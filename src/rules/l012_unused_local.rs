//! L012 — unused-local
//!
//! An unused local is M1 Build Error 1350. An expand-local binding can only
//! be used in its own body. Elsewhere we count any matching identifier as a
//! use, including a possible compile-time substitution.

use std::collections::HashMap;

use crate::diagnostic::{LintCode, LintDiagnostic};
use crate::rules::Rule;
use m1_core::{Field, Kind, Node, Severity};

pub struct UnusedLocal;

impl Rule for UnusedLocal {
    fn code(&self) -> LintCode {
        LintCode::L012
    }
    fn name(&self) -> &'static str {
        "unused-local"
    }

    fn check_node(&self, node: &Node, _source: &str, diags: &mut Vec<LintDiagnostic>) {
        // Run once per file, off the root node.
        if node.kind() != Kind::SourceFile {
            return;
        }
        let mut decls: Vec<Node> = Vec::new();
        let mut references = Vec::new();
        collect(*node, &mut decls, &mut references);
        let mut used = HashMap::<&str, Vec<usize>>::new();
        for reference in &references {
            used.entry(reference.text())
                .or_default()
                .push(reference.byte_range().start);
        }
        let templates: Vec<_> = references
            .iter()
            .filter(|n| n.text().contains("$("))
            .collect();

        for name in decls {
            let body = std::iter::successors(name.parent(), |p| p.parent())
                .find(|p| p.kind() == Kind::ExpandStatement)
                .map(|p| p.byte_range());
            let visible = |offset| body.as_ref().is_none_or(|b| b.contains(&offset));
            if used
                .get(name.text())
                .is_some_and(|positions| positions.iter().copied().any(visible))
            {
                continue;
            }
            // An expand can generate references or declarations with a spelling
            // absent from the source. Only diagnose a provably unused local.
            let may_be_used = if name.text().contains("$(") {
                references.iter().any(|r| {
                    visible(r.byte_range().start) && possible_expansion(name.text(), r.text())
                })
            } else {
                templates.iter().any(|r| {
                    visible(r.byte_range().start) && possible_expansion(r.text(), name.text())
                })
            };
            if !may_be_used {
                diags.push(LintDiagnostic::new(
                    LintCode::L012,
                    name.range(),
                    name.byte_range(),
                    Severity::Error,
                    format!("local `{}` is never used", name.text()),
                ));
            }
        }
    }
}

// Keep comparisons conservative when both spellings contain substitutions.
// Fixed prefixes and suffixes are enough to rule out unrelated identifiers.
fn possible_expansion(template: &str, candidate: &str) -> bool {
    let (prefix, rest) = template
        .split_once("$(")
        .expect("template contains an interpolation");
    let Some((_, suffix)) = rest.rsplit_once(')') else {
        return false;
    };
    if !candidate.contains("$(") {
        let Some(middle) = candidate
            .strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(suffix))
        else {
            return false;
        };
        return if rest.contains("$(") {
            // Several counters can surround fixed text. A possible expansion
            // must at least start and end with a substituted counter digit.
            middle.starts_with(|c: char| c.is_ascii_digit())
                && middle.ends_with(|c: char| c.is_ascii_digit())
        } else {
            !middle.is_empty() && middle.bytes().all(|b| b.is_ascii_digit())
        };
    }
    let (other_prefix, rest) = candidate.split_once("$(").unwrap();
    let Some((_, other_suffix)) = rest.rsplit_once(')') else {
        return false;
    };
    (prefix.starts_with(other_prefix) || other_prefix.starts_with(prefix))
        && (suffix.ends_with(other_suffix) || other_suffix.ends_with(suffix))
}

/// Walk the tree once: record each `local_declaration`'s name node as a
/// declaration, and every other identifier's text as a use.
///
/// Iterative (explicit stack) rather than recursive: a deeply nested expression
/// such as `1+1+…+1` parses to a long BinaryExpression chain, and a recursive
/// descent would overflow the native stack and abort the process. Visiting every
/// node via an explicit stack collects the same declarations and uses at any
/// depth (collection order is irrelevant — both outputs are sets/lists).
fn collect<'a>(node: Node<'a>, decls: &mut Vec<Node<'a>>, used: &mut Vec<Node<'a>>) {
    let mut stack: Vec<Node<'a>> = vec![node];
    while let Some(node) = stack.pop() {
        let decl_name = (node.kind() == Kind::LocalDeclaration)
            .then(|| node.child_by_field(Field::Name))
            .flatten();
        if let Some(n) = decl_name {
            decls.push(n);
        }
        for child in node.children() {
            if child.kind() == Kind::Identifier {
                // The declaration's own name node is a definition, not a use.
                let is_decl_name = decl_name.is_some_and(|d| d.byte_range() == child.byte_range());
                if !is_decl_name {
                    used.push(child);
                }
            }
            stack.push(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registry;
    use crate::runner::Runner;

    fn runner() -> Runner {
        let mut r = Registry::empty();
        r.register(Box::new(UnusedLocal));
        Runner::new(r)
    }

    fn codes(src: &str) -> Vec<LintCode> {
        runner()
            .run_source(src)
            .diagnostics
            .into_iter()
            .map(|d| d.code)
            .collect()
    }

    #[test]
    fn flags_unused_local() {
        assert!(codes("local x = 1;\n").contains(&LintCode::L012));
    }

    #[test]
    fn does_not_flag_used_local() {
        assert!(!codes("local x = 1;\nOut = x + 2;\n").contains(&LintCode::L012));
    }

    #[test]
    fn used_in_member_or_call_counts() {
        // referenced as part of a larger expression
        assert!(!codes("local x = 1;\nlocal y = x;\nOut = y;\n").contains(&LintCode::L012));
    }

    #[test]
    fn reassignment_counts_as_use() {
        // write-only locals are not flagged (the LHS identifier counts) — the
        // safe choice to avoid false positives on legitimate patterns.
        assert!(!codes("local x = 1;\nx = 2;\n").contains(&LintCode::L012));
    }

    #[test]
    fn flags_only_the_unused_one() {
        let cs = codes("local used = 1;\nlocal dead = 2;\nOut = used;\n");
        assert_eq!(cs.iter().filter(|c| **c == LintCode::L012).count(), 1);
    }
    #[test]
    fn concrete_uses_must_be_possible_in_the_same_expand() {
        let src = "expand (I = 1 to 2) { local xyz_$(I) = 1; local foo_$(I)_bar = 2; Out = x + foo_bar; }";
        let findings = runner().run_source(src).diagnostics;
        assert_eq!(findings.len(), 2);
        assert!(findings.iter().all(|d| d.inner.severity == Severity::Error));

        let sibling =
            "expand (I = 1 to 1) { local f$(I) = 1; } expand (I = 1 to 1) { Out = f$(I); }";
        assert_eq!(codes(sibling), [LintCode::L012]);
        let legitimate = "expand (I = 1 to 1) { local f$(I) = 1; Out = f1; }";
        assert!(codes(legitimate).is_empty());
    }
}
