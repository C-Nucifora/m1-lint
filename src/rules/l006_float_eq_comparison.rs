//! L006 — float-eq-comparison
//!
//! Flags equality comparisons (`==`, `!=`, `eq`, `neq`) where at least one
//! immediate operand is a float literal. This is a CST-only heuristic; it does
//! not flag float *variables* (those require type information).

use crate::diagnostic::{LintCode, LintDiagnostic};
use crate::rules::Rule;
use m1_core::{Field, Kind, Node, Severity};

/// L006 — flags equality comparisons against float literals.
pub struct FloatEqComparison;

/// Returns true if the node is a float literal.
///
/// Float notation is detected by the presence of a `.` or an exponent marker
/// (`e`/`E`). Hexadecimal literals (`0x..`) are always integers and must be
/// excluded first: their digits include `e`/`E`/`f` (e.g. `0xE5`, `0xBEEF`,
/// `0xFACE`), which would otherwise be misread as an exponent marker and flag a
/// plain integer comparison as a float one.
fn is_float_literal(node: &Node) -> bool {
    let node = unwrap_numeric(node);
    if node.kind() != Kind::Number {
        return false;
    }
    let text = node.text();
    // In digit-led templates such as 10$(NODE), E belongs to the variable.
    // Hexadecimal digits can also contain E without indicating an exponent.
    if text.contains("$(") || text.starts_with("0x") || text.starts_with("0X") {
        return false;
    }
    text.contains(['.', 'e', 'E'])
}

/// Parentheses and numeric negation preserve the operand's numeric type.
fn unwrap_numeric<'a>(node: &Node<'a>) -> Node<'a> {
    let mut cur = *node;
    loop {
        let inner = match cur.kind() {
            Kind::ParenthesizedExpression => {
                cur.named_child_nodes().find(|child| !child.is_comment())
            }
            Kind::UnaryExpression
                if cur
                    .child_by_field(Field::Operator)
                    .is_some_and(|op| op.kind() == Kind::Minus) =>
            {
                cur.named_child_nodes().find(|child| !child.is_comment())
            }
            _ => None,
        };
        let Some(inner) = inner else { break };
        cur = inner;
    }
    cur
}

/// Returns true if the node is an equality operator token.
///
/// Both the symbolic (`==`, `!=`) and the keyword (`eq`, `neq`) forms are
/// equality comparisons.
fn is_eq_op(kind: Kind) -> bool {
    matches!(kind, Kind::EqEq | Kind::BangEq | Kind::Eq | Kind::Neq)
}

/// The name of a `local` declared with a float type — either an explicit float
/// type annotation (`local <Float> x` / `<Floating Point>`) or a float-literal
/// initializer (`local x = 1.5`). `None` for any other local. This is a
/// syntactic heuristic: it cannot see the type of a local copied from a channel
/// (`local x = Group.Channel;`), which would need the project type model.
fn float_local_name(decl: &Node) -> Option<String> {
    let kids = decl.named_children();
    let name = kids
        .iter()
        .find(|c| c.kind() == Kind::Identifier)?
        .text()
        .to_string();
    let float_anno = kids
        .iter()
        .any(|c| c.kind() == Kind::TypeAnnotation && c.text().contains("Float"));
    let float_init = decl
        .child_by_field(Field::Value)
        .is_some_and(|value| is_float_literal(&value));
    (float_anno || float_init).then_some(name)
}

impl Rule for FloatEqComparison {
    fn code(&self) -> LintCode {
        LintCode::L006
    }
    fn name(&self) -> &'static str {
        "float-eq-comparison"
    }

    fn check_node(&self, node: &Node, _source: &str, diags: &mut Vec<LintDiagnostic>) {
        if node.kind() != Kind::BinaryExpression {
            return;
        }
        let children = node.children();
        let has_eq_op = children.iter().any(|c| is_eq_op(c.kind()));
        if !has_eq_op {
            return;
        }
        // Check direct children AND see through any parenthesized-expression
        // wrappers so that `a eq (1.5)` is caught as well as `a eq 1.5`.
        let has_float = children.iter().any(is_float_literal);
        if has_float {
            diags.push(LintDiagnostic::new(
                LintCode::L006,
                node.range(),
                node.byte_range(),
                Severity::Error,
                "never compare floats with equality operators; use a tolerance check",
            ));
        }
    }

    /// File-scope pass that extends L006 to float-typed *locals* (#88). The
    /// per-node pass only sees float *literals*; here we first collect the locals
    /// declared float (annotation or float-literal init), then flag equality
    /// comparisons against them. Comparisons that already contain a float literal
    /// are left to `check_node` so each is reported exactly once.
    ///
    /// Uses the CST the runner already parsed (`check_file_cst`) rather than
    /// re-parsing the source.
    fn check_file_cst(
        &self,
        cst: &m1_core::Cst,
        _source: &str,
        _lines: &[&str],
        diags: &mut Vec<LintDiagnostic>,
    ) {
        let root = cst.root();
        let mut float_locals = std::collections::HashMap::new();
        let mut declarations = std::collections::HashMap::<String, usize>::new();
        for n in root.descendants() {
            if n.kind() != Kind::LocalDeclaration {
                continue;
            }
            if let Some(name) = n.child_by_field(Field::Name) {
                *declarations.entry(name.text().to_string()).or_default() += 1;
            }
            if let Some(name) = float_local_name(&n) {
                float_locals.insert(name, n);
            }
        }
        // Without name resolution, redeclarations cannot be attributed safely.
        float_locals.retain(|name, _| declarations.get(name) == Some(&1));
        if float_locals.is_empty() {
            return;
        }
        for n in root.descendants() {
            if n.kind() != Kind::BinaryExpression {
                continue;
            }
            let children = n.children();
            if !children.iter().any(|c| is_eq_op(c.kind())) {
                continue;
            }
            // `check_node` already reports a comparison that has a float literal
            // including parentheses and numeric negation.
            if children.iter().any(is_float_literal) {
                continue;
            }
            // Check named children but also peel parentheses so that `(f) eq 2`
            // is caught when `f` is a float-typed local.
            let touches_float_local = n.named_children().iter().any(|c| {
                let inner = unwrap_numeric(c);
                if inner.kind() != Kind::Identifier {
                    return false;
                }
                let Some(decl) = float_locals.get(inner.text()) else {
                    return false;
                };
                let Some(scope) = decl.parent() else {
                    return false;
                };
                let usage = inner.byte_range();
                // A same-spelled channel outside the local's block is unrelated.
                decl.byte_range().end <= usage.start && usage.end <= scope.byte_range().end
            });
            if touches_float_local {
                diags.push(LintDiagnostic::new(
                    LintCode::L006,
                    n.range(),
                    n.byte_range(),
                    Severity::Error,
                    "never compare floats with equality operators; use a tolerance check",
                ));
            }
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
        r.register(Box::new(FloatEqComparison));
        Runner::new(r)
    }

    #[test]
    fn numeric_unwrapping_preserves_local_scope() {
        for (source, count) in [
            (
                "if (enabled) { local threshold = -1.5; Out = -threshold eq a; }",
                1,
            ),
            (
                "if (enabled) { local threshold = -1.5; } Out = -threshold eq a;",
                0,
            ),
            ("Out = -threshold eq a; local threshold = -1.5;", 0),
            (
                "local threshold = -1.5; if (enabled) { local threshold = 1; Out = -threshold eq a; }",
                0,
            ),
        ] {
            let result = runner().run_source(source);
            assert!(result.syntax_errors.is_empty(), "{source}");
            assert_eq!(result.diagnostics.len(), count, "{source}");
        }
    }

    #[test]
    fn flags_float_eq_eq() {
        let source = "x = a == 1.0;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().any(|d| d.code == LintCode::L006));
    }

    #[test]
    fn recognizes_negative_and_parenthesized_float_operands_and_locals() {
        for op in ["==", "!=", "eq", "neq"] {
            for literal in ["-1.5", "(((-1.5)))", "-(/* value */ 1.5)"] {
                for comparison in [format!("a {op} {literal}"), format!("{literal} {op} a")] {
                    let source = format!("Out = {comparison};\n");
                    let result = runner().run_source(&source);
                    assert!(result.syntax_errors.is_empty(), "{source}");
                    assert_eq!(result.diagnostics.len(), 1, "{source}");
                }
                let source = format!("local threshold = {literal};\nOut = -threshold {op} a;\n");
                let result = runner().run_source(&source);
                assert!(result.syntax_errors.is_empty(), "{source}");
                assert_eq!(result.diagnostics.len(), 1, "{source}");
            }
        }
        for source in [
            "Out = a eq -1;",
            "Out = a eq -(0xFE);",
            "Out = a eq !(1.5);",
            "local threshold = -(0xFE); Out = a eq threshold;",
        ] {
            assert!(
                runner().run_source(source).diagnostics.is_empty(),
                "{source}"
            );
        }
    }

    #[test]
    fn flags_float_bang_eq() {
        let source = "x = a != 0.5;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().any(|d| d.code == LintCode::L006));
    }

    #[test]
    fn flags_float_with_eq_keyword() {
        let source = "x = a eq 1.0;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().any(|d| d.code == LintCode::L006));
    }

    #[test]
    fn no_false_positive_int_eq() {
        let source = "x = a == 1;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().all(|d| d.code != LintCode::L006));
    }

    #[test]
    fn no_false_positive_hex_literal_with_e() {
        // A hex literal whose digits include `e`/`E`/`f` (e.g. `0xE5`, `0xBEEF`,
        // `0xFACE`) is an *integer*, not a float — the `e` is a hex digit, not an
        // exponent marker. Equality comparison against it must NOT be flagged.
        for lit in ["0xE5", "0xBEEF", "0xFACE", "0xface", "0x1e", "0xDEAD"] {
            let source = format!("x = mask == {lit};\n");
            let result = runner().run_source(&source);
            assert!(
                result.diagnostics.iter().all(|d| d.code != LintCode::L006),
                "hex literal {lit} must not be treated as a float: {:?}",
                result.diagnostics
            );
        }
    }

    #[test]
    fn ignores_exponent_letters_in_digit_led_templates() {
        for expr in ["10$(NODE)", "(10$(SEG))", "-10$(ENABLED)"] {
            let source = format!("local value = {expr};\nOut = {expr} eq value;\n");
            let result = runner().run_source(&source);
            assert!(result.syntax_errors.is_empty(), "{source}");
            assert!(result.diagnostics.is_empty(), "{source}");
        }
        let result = runner().run_source("Out = 10$(NODE) eq 1.0e2;");
        assert!(result.syntax_errors.is_empty());
        assert_eq!(result.diagnostics.len(), 1);
    }

    #[test]
    fn still_flags_decimal_exponent_float() {
        // Scientific notation requires a decimal mantissa in M1.
        for lit in ["1.0e3", "2.5E-2", "1.0", "0.5"] {
            let source = format!("x = a == {lit};\n");
            let result = runner().run_source(&source);
            assert!(
                result.syntax_errors.is_empty(),
                "invalid float literal {lit}"
            );
            assert!(
                result.diagnostics.iter().any(|d| d.code == LintCode::L006),
                "float literal {lit} should be flagged: {:?}",
                result.diagnostics
            );
        }
    }

    #[test]
    fn no_false_positive_eq_idents() {
        let source = "x = a eq b;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().all(|d| d.code != LintCode::L006));
    }

    #[test]
    fn flags_local_initialized_from_float_literal() {
        // #88: a local whose initializer is a float literal is float-typed; an
        // equality comparison against it is the same bug as a bare float literal.
        let source = "local threshold = 1.5;\nx = speed eq threshold;\n";
        let result = runner().run_source(source);
        assert!(
            result.diagnostics.iter().any(|d| d.code == LintCode::L006),
            "comparison against a float-literal-initialized local should flag: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn flags_local_with_float_type_annotation() {
        let source = "local <Float> speed = 0.0;\nx = speed eq limit;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().any(|d| d.code == LintCode::L006));
    }

    #[test]
    fn no_false_positive_integer_local() {
        // An integer-initialized local compared with an int literal must not flag.
        let source = "local count = 1;\nx = count eq 2;\n";
        let result = runner().run_source(source);
        assert!(result.diagnostics.iter().all(|d| d.code != LintCode::L006));
    }

    #[test]
    fn float_local_comparison_flagged_exactly_once() {
        // A float literal *and* a float local in the same comparison must produce
        // only one L006 (the check_node + check_file passes must not double-count).
        let source = "local t = 1.5;\nx = t eq 2.0;\n";
        let result = runner().run_source(source);
        assert_eq!(
            result
                .diagnostics
                .iter()
                .filter(|d| d.code == LintCode::L006)
                .count(),
            1,
            "exactly one L006: {:?}",
            result.diagnostics
        );
    }

    // --- parenthesized operand tests ---

    #[test]
    fn flags_paren_float_literal_rhs() {
        // x = a eq (1.5)  — float literal wrapped in parens on RHS
        let source = "x = a eq (1.5);\n";
        let result = runner().run_source(source);
        assert!(
            result.diagnostics.iter().any(|d| d.code == LintCode::L006),
            "paren-wrapped float literal on RHS should flag: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn flags_paren_float_local_lhs() {
        // local f = 1.5; y = (f) eq 2  — float local wrapped in parens on LHS
        let source = "local f = 1.5;\ny = (f) eq 2;\n";
        let result = runner().run_source(source);
        assert!(
            result.diagnostics.iter().any(|d| d.code == LintCode::L006),
            "paren-wrapped float local on LHS should flag: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn flags_both_operands_parenthesized() {
        // local f = 1.5; z = (f) eq (2.0)  — both operands paren-wrapped
        let source = "local f = 1.5;\nz = (f) eq (2.0);\n";
        let result = runner().run_source(source);
        assert_eq!(
            result
                .diagnostics
                .iter()
                .filter(|d| d.code == LintCode::L006)
                .count(),
            1,
            "both paren-wrapped operands: exactly one L006: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn no_false_positive_paren_int_literal() {
        // x = a == (1)  — int in parens must NOT flag
        let source = "x = a == (1);\n";
        let result = runner().run_source(source);
        assert!(
            result.diagnostics.iter().all(|d| d.code != LintCode::L006),
            "paren-wrapped int literal should not flag: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn no_false_positive_paren_ident_not_float_local() {
        // local n = 1; x = (n) eq 2  — non-float local in parens must NOT flag
        let source = "local n = 1;\nx = (n) eq 2;\n";
        let result = runner().run_source(source);
        assert!(
            result.diagnostics.iter().all(|d| d.code != LintCode::L006),
            "paren-wrapped non-float local should not flag: {:?}",
            result.diagnostics
        );
    }
}
