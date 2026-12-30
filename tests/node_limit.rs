//! The limit of nodes that `parse_within` puts on a document.
//!
//! The count has to be exact: a host adds up the counts of several parses and
//! gives the nodes back when it drops a tree.

use accent_proust::ast::Node;
use accent_proust::parse::{
    NodeLimitExceeded, ParseOptions, PulldownTokenizer, parse_with, parse_within,
};

fn within<'s>(source: &'s str, nodes: &mut usize) -> Result<Node<'s>, NodeLimitExceeded> {
    parse_within(source, &PulldownTokenizer::new(), &options(), nodes)
}

fn options<'s>() -> ParseOptions<'s> {
    ParseOptions::new().allow_comments(true).slots(true)
}

fn whole(source: &str) -> Node<'_> {
    parse_with(source, &PulldownTokenizer::new(), &options())
}

fn count(node: &Node<'_>) -> usize {
    let mut nodes = 0;
    let mut open = vec![node];
    while let Some(node) = open.pop() {
        nodes += 1;
        open.extend(&node.children);
        open.extend(node.slots.values());
    }
    nodes
}

/// Each way a node can come into the tree.
const DOCUMENTS: &[&str] = &[
    "",
    "one\n",
    "one *two* **three** ~~four~~ `five`\nsix  \nseven\n",
    "# Title {% #id .cls %}\n\n---\n\n> quote\n",
    "- a\n- b\n\n1. c\n\n   d\n",
    "| a | b |\n| - | - |\n| c | d |\n",
    "\\* escaped \\* and &lt; joined into one text\n",
    "[a](/b) <https://c.d> <i>raw</i>\n",
    "```js\ncode\n```\n\n```text {% process=true %}\na {% x /%} b\n```\n",
    "{% a %}\ntext {% b /%} {% $c %} {% ! %}\n{% /a %}\n",
    "- {% a %}\n  in a tight item\n  {% /a %}\n",
    "{% open %}\n\n{% open %}\n\ntext {% open %}\n",
    "{% /closed %}\n",
    "<!-- a\ncomment -->\n\ntext <!-- inline -->\n",
    "{% a %}\n{% slot \"one\" %}\nx\n{% /slot %}\n{% /a %}\n",
];

/// The parse builds nodes here that are not in the tree, or the table rewrite
/// adds some, so a limit of the size of the tree can refuse them.
const REBUILT: &[&str] = &[
    "![a *label*](/b.png)\n",
    "{% table %}\n* a\n* b\n---\n* c\n* d\n{% /table %}\n",
    "{% table %}\n---\n* c\n\nno row\n{% /table %}\n",
    "{% a %}\n{% slot \"one\" %}\nx\n{% /slot %}\n{% slot \"one\" %}\ny\n{% /slot %}\n{% /a %}\n",
    "- text\n  {% a /%}\n",
];

#[test]
fn the_count_is_the_number_of_nodes_in_the_tree() {
    for source in DOCUMENTS.iter().chain(REBUILT) {
        let mut nodes = 1000;
        let document = within(source, &mut nodes).expect("the document is small");
        assert_eq!(1000 - nodes, count(&document), "{source:?}");
        assert_eq!(document, whole(source), "{source:?}");
    }
}

#[test]
fn a_document_has_at_most_the_nodes_of_the_limit() {
    for source in DOCUMENTS.iter().chain(REBUILT) {
        let size = count(&whole(source));
        if DOCUMENTS.contains(source) {
            assert!(within(source, &mut size.clone()).is_ok(), "{source:?}");
        }
        for limit in 0..size {
            let mut nodes = limit;
            assert!(within(source, &mut nodes).is_err(), "{limit}: {source:?}");
            assert_eq!(nodes, limit, "a refused parse takes nothing: {source:?}");
        }
    }
}

#[test]
fn one_counter_bounds_several_parses() {
    let mut nodes = 10;
    assert!(within("one\n", &mut nodes).is_ok());
    assert!(within("two\n", &mut nodes).is_ok());
    assert_eq!(nodes, 2);
    assert!(within("three\n", &mut nodes).is_err());
}

/// One text event of the tokenizer holds all of these tags, so the limit has
/// to end the tree inside an event too.
#[test]
fn a_hostile_document_is_refused() {
    for one in [
        "{%x%}",
        "{% x /%}",
        "{% x %}\n",
        "a\n\n",
        "*a*",
        "> ",
        "|a",
        "<b>\n",
    ] {
        let source = one.repeat(20_000);
        let mut nodes = 1000;
        let refused = within(&source, &mut nodes).is_err();
        assert_eq!(refused, count(&whole(&source)) > 1000, "{one:?}");
    }
}
