//! Setext headings are undone, as upstream's disabled `lheading` rule has it.
//!
//! The parser tells a setext heading from an ATX heading by its span. These
//! cases pin the shapes where the obvious test, "does the span start with
//! `#`", gets it wrong: a `#` that does not open an ATX heading (#81).

mod support;

use accent_proust::ast::ErrorLevel;
use accent_proust::builtins;
use accent_proust::parse::parse;
use accent_proust::validate::validate_tree;
use support::outline;

const PARAGRAPH_THEN_HR: &str = "\
document
  paragraph
    inline
      text content=\"{}\"
  hr
";

fn paragraph_then_hr(text: &str) -> String {
    PARAGRAPH_THEN_HR.replace("{}", text)
}

#[test]
fn a_plain_line_over_dashes_is_a_paragraph_and_a_rule() {
    assert_eq!(outline(&parse("Foo\n---\n")), paragraph_then_hr("Foo"));
}

#[test]
fn a_hash_without_a_space_over_dashes_is_a_paragraph_and_a_rule() {
    assert_eq!(outline(&parse("#a\n---\n")), paragraph_then_hr("#a"));
    assert_eq!(
        outline(&parse("#5 bolt\n---\n")),
        paragraph_then_hr("#5 bolt")
    );
}

#[test]
fn an_indented_hash_line_over_dashes_is_a_paragraph_and_a_rule() {
    assert_eq!(outline(&parse("  #a\n---\n")), paragraph_then_hr("#a"));
}

#[test]
fn a_hash_without_a_space_over_equals_is_one_paragraph() {
    assert_eq!(
        outline(&parse("#a\n===\n")),
        "\
document
  paragraph
    inline
      text content=\"#a\"
      softbreak
      text content=\"===\"
"
    );
}

#[test]
fn a_hash_line_over_dashes_in_a_blockquote_is_a_paragraph_and_a_rule() {
    assert_eq!(
        outline(&parse("> #a\n> ---\n")),
        "\
document
  blockquote
    paragraph
      inline
        text content=\"#a\"
    hr
"
    );
}

/// The tree upstream gives `Foo` over `===`: one paragraph, the underline a
/// continuation line after a break of the given kind.
fn continued(indent: &str, text: &str, breaker: &str) -> String {
    format!(
        "{indent}paragraph\n{indent}  inline\n{indent}    text content=\"{text}\"\n\
         {indent}    {breaker}\n{indent}    text content=\"===\"\n"
    )
}

#[test]
fn equals_in_a_blockquote_continue_the_paragraph() {
    for source in ["> Foo\n> ===\n", "> #a\n> ===\n"] {
        let text = if source.contains("#a") { "#a" } else { "Foo" };
        assert_eq!(
            outline(&parse(source)),
            format!(
                "document\n  blockquote\n{}",
                continued("    ", text, "softbreak")
            ),
            "{source:?}"
        );
    }
}

#[test]
fn indented_equals_continue_the_paragraph_without_their_indent() {
    assert_eq!(
        outline(&parse("  Foo\n  ===\n")),
        format!("document\n{}", continued("  ", "Foo", "softbreak"))
    );
}

#[test]
fn equals_after_a_hard_break_keep_it() {
    let hard = format!("document\n{}", continued("  ", "Foo", "hardbreak"));
    assert_eq!(outline(&parse("Foo  \n===\n")), hard);
    assert_eq!(outline(&parse("Foo\\\n===\n")), hard);
    // An escaped backslash is text, and the break is soft.
    assert_eq!(
        outline(&parse("Foo\\\\\n===\n")),
        format!("document\n{}", continued("  ", "Foo\\\\", "softbreak"))
    );
}

#[test]
fn bare_carriage_returns_end_lines() {
    assert_eq!(
        outline(&parse("Foo\r===\r")),
        format!("document\n{}", continued("  ", "Foo", "softbreak"))
    );
    assert_eq!(outline(&parse("#a\r---\r")), paragraph_then_hr("#a"));
    assert_eq!(outline(&parse("#a\r\n---\r\n")), paragraph_then_hr("#a"));
    // Each underline is uncovered by the one before it.
    assert_eq!(
        outline(&parse("a\r-\r-\r-\r")),
        outline(&parse("a\n-\n-\n-\n"))
    );
}

#[test]
fn the_rule_covers_only_the_underline() {
    let document = parse("#a\r---\r");
    let rule = &document.children[1];
    let location = rule.location.as_ref().expect("a location");
    assert_eq!(location.text.trim_end(), "---");

    let document = parse("> #a\n> ---\n");
    let rule = &document.children[0].children[1];
    let location = rule.location.as_ref().expect("a location");
    assert_eq!(location.text.trim_end(), "---");
}

#[test]
fn lines_after_equals_continue_the_paragraph() {
    assert_eq!(
        outline(&parse("Foo\n===\nbar\n")),
        "\
document
  paragraph
    inline
      text content=\"Foo\"
      softbreak
      text content=\"===\"
      softbreak
      text content=\"bar\"
"
    );
}

#[test]
fn short_dashes_continue_the_paragraph() {
    for dashes in ["-", "--"] {
        assert_eq!(
            outline(&parse(&format!("Foo\n{dashes}\n"))),
            format!(
                "document\n  paragraph\n    inline\n      text content=\"Foo\"\n      \
                 softbreak\n      text content=\"{dashes}\"\n"
            )
        );
    }
}

#[test]
fn a_backslash_before_equals_inside_a_tag_is_spent_on_the_break() {
    assert_eq!(
        outline(&parse("{% x %}a\\\n===\n{% /x %}\n")),
        outline(&parse("{% x %}a\\\nb\n{% /x %}\n")).replace("\"b\"", "\"===\"")
    );
}

#[test]
fn an_undone_heading_in_a_tight_item_has_no_paragraph() {
    // #87: the item stays tight, so its text sits directly in it.
    for (source, rest) in [
        ("- Foo\n  ---\n", "      hr\n"),
        (
            "- Foo\n  ===\n",
            "        softbreak\n        text content=\"===\"\n",
        ),
    ] {
        assert_eq!(
            outline(&parse(source)),
            format!(
                "document\n  list ordered=false marker=\"-\"\n    item\n      inline\n        \
                 text content=\"Foo\"\n{rest}"
            ),
            "{source:?}"
        );
    }
}

#[test]
fn an_atx_heading_stays_a_heading() {
    for (source, level) in [
        ("# a\n", 1),
        ("## a\n", 2),
        ("#\n", 1),
        ("# a", 1),
        ("# a\r\n", 1),
        ("#\ta\n", 1),
        ("   ### a ###\n", 3),
        ("> # a\n", 1),
    ] {
        let tree = outline(&parse(source));
        assert!(
            tree.contains(&format!("heading level={level}")),
            "{source:?} lost its heading:\n{tree}"
        );
    }
}

#[test]
fn an_atx_heading_followed_by_dashes_is_a_heading_and_a_rule() {
    assert_eq!(
        outline(&parse("# a\n---\n")),
        "\
document
  heading level=1
    inline
      text content=\"a\"
  hr
"
    );
}

#[test]
fn a_title_over_an_undone_underline_keeps_its_marker() {
    for (source, expected) in [
        ("[x](/u 'a\n===\n')\n", "title=\"a\\n===\\n\""),
        ("![a](/u 'a\n===\n')\n", "title=\"a\\n===\\n\""),
        ("[x](/u 'a\n--\n')\n", "title=\"a\\n--\\n\""),
        ("[x]\n\n[x]: /u 'a\n===\n'\n", "title=\"a\\n===\\n\""),
    ] {
        let tree = outline(&parse(source));
        assert!(tree.contains(expected), "{source:?}:\n{tree}");
        assert!(!tree.contains('\u{1}'), "{source:?}:\n{tree}");
    }
}

#[test]
fn a_control_character_the_author_wrote_is_kept() {
    for c in ['\u{1}', '\u{2}'] {
        let source = format!("a{c}b\n\nFoo\n===\n");
        let tree = outline(&parse(&source));
        assert!(
            tree.contains(&format!("text content=\"a{}b\"", c.escape_debug())),
            "{source:?}:\n{tree}"
        );
        assert!(tree.contains("text content=\"===\""), "{source:?}:\n{tree}");
    }
}

/// The bytes that a small document may tokenize again.
const BUDGET: usize = 10_000_000;

/// More underlines than the budget lets the parser undo, each uncovered by the
/// one before: the rest stays a heading and a list, and their text is kept.
#[test]
fn underlines_past_the_budget_stay_as_the_tokenizer_reads_them() {
    let underlines = 3000;
    let source = format!("a\n{}", "-\n".repeat(underlines));
    let undone = BUDGET / source.len();
    let drawn = outline(&parse(&source));
    assert_eq!(drawn.matches("heading level=2").count(), 1);
    assert_eq!(drawn.matches("text content=\"-\"").count(), undone);
    assert_eq!(drawn.matches("  item\n").count(), underlines - undone - 1);
}

/// Raw HTML that only the last reading uncovers is still text, and nothing in
/// it is read as markdown. With one underline less, another reading does that.
#[test]
fn raw_html_left_after_the_last_reading_stays_text() {
    let html = "<!-- *x* ok -->";
    let source = |underlines| format!("a\n{}      {html}\n", "-\n".repeat(underlines));
    // The budget has exactly one reading for each of these underlines.
    let underlines = 2230;
    assert_eq!(BUDGET / source(underlines).len(), underlines);
    let left = outline(&parse(&source(underlines)));
    assert!(left.contains(&format!("text content=\"{html}\"")));
    assert!(!left.contains("em marker"));
    assert!(outline(&parse(&source(underlines - 1))).contains("em marker"));
}

/// The budget is one for the document, so a run after one that spent it has
/// none, and a small run that fits what is left is still read again.
#[test]
fn the_runs_of_a_document_share_the_budget() {
    let chain = format!("a\n{}", "-\n".repeat(3000));
    let source = format!("{chain}{{% t /%}}\n{chain}{{% t /%}}\nb\n-\n");
    let drawn = outline(&parse(&source));
    assert_eq!(
        drawn.matches("heading level=2").count(),
        2,
        "{}",
        drawn.len()
    );
}

/// A sample whose opening fence an HTML block hides. Until it is read again,
/// every later fence opens where one closes.
const SAMPLE: &str = "<details>\n```\nline 1\n\nline 2\n```\n</details>\n\n";

/// Each reading of the run uncovers one sample, so many samples need many
/// readings. All of them are read as the first one is.
#[test]
fn many_fences_behind_html_lines_stay_code() {
    let one = outline(&parse(SAMPLE));
    let body = one.strip_prefix("document\n").expect("a document");
    assert_eq!(body.matches("fence content=\"line 1").count(), 1, "{one}");
    for samples in [60, 150] {
        let many = outline(&parse(&SAMPLE.repeat(samples)));
        assert_eq!(
            many,
            format!("document\n{}", body.repeat(samples)),
            "{samples}"
        );
    }
}

/// The lines of each `reading-budget-exceeded` error that `validate_tree`
/// gives, counted from 0.
fn budget_errors(source: &str) -> Vec<usize> {
    let document = parse(source);
    validate_tree(&document, &builtins::config())
        .into_iter()
        .filter(|found| found.error.id == "reading-budget-exceeded")
        .map(|found| {
            assert_eq!(found.error.level, ErrorLevel::Error);
            found.lines[0]
        })
        .collect()
}

#[test]
fn a_document_within_the_budget_has_no_error_for_it() {
    assert_eq!(budget_errors("a\n-\n-\n"), []);
    assert_eq!(budget_errors(&SAMPLE.repeat(150)), []);
}

/// One error, on the first line that the last reading would still change.
#[test]
fn past_the_budget_an_error_names_the_first_line_left() {
    let source = format!("a\n{}", "-\n".repeat(3000));
    let undone = BUDGET / source.len();
    // The `a`, then one line for each underline that was undone.
    assert_eq!(budget_errors(&source), [undone + 1]);
    // And for raw HTML, which only the last reading uncovers.
    let html = format!("a\n{}      <!-- *x* ok -->\n", "-\n".repeat(2230));
    assert_eq!(budget_errors(&html), [2231]);
}

/// Each run that is left has its own error.
#[test]
fn each_run_past_the_budget_has_one_error() {
    let chain = format!("a\n{}", "-\n".repeat(3000));
    let source = format!("{chain}{{% t /%}}\n{chain}");
    let undone = BUDGET / chain.len();
    // The second run has no reading left but its first.
    assert_eq!(budget_errors(&source), [undone + 1, 3002 + 1]);
}
