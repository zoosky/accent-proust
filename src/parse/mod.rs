//! Segmentation and document parsing: source text in, AST out.
//!
//! Mirrors upstream `src/parser.ts` and `src/tokenizer/`, and is the one part
//! of the port with no line-by-line source. Upstream hooks markdown-it's block
//! ruler, inline ruler, and a core pass; none of those exist here.
//!
//! The Rust equivalent is a segmenter over the raw text -- block-level `{% %}`
//! line detection, inline spans inside text runs, fence interception -- that
//! feeds each Markdown segment to a `Tokenizer` and lifts the resulting
//! events, with their source spans, into the AST under the current tag scope.
//! The behaviour to reproduce is the behaviour the conformance corpus fixes,
//! not markdown-it's mechanics.
//!
//! `Tokenizer` is the seam that keeps the CommonMark engine a detail. The
//! bundled implementation over pulldown-cmark sits behind the
//! `pulldown-cmark-tokenizer` feature; a host that already parses CommonMark
//! can implement the trait instead and avoid compiling a second parser.

mod annotate;
mod document;
mod scan;
mod segment;
mod tokenizer;

#[cfg(feature = "pulldown-cmark-tokenizer")]
mod pulldown;

pub use scan::{CLOSE, OPEN, contains_markdoc_tag_in_url, find_tag_end};
pub use tokenizer::{Alignment, Container, ContainerKind, Event, Spanned, Tokenizer};

#[cfg(feature = "pulldown-cmark-tokenizer")]
pub use pulldown::PulldownTokenizer;

use std::ops::Range;

use crate::ast::{Node, NodeType};
use crate::transform;

/// How to parse a document.
///
/// Upstream spreads these across two objects -- `new Tokenizer({allowComments,
/// allowLinkValidation, ...})` and `parse(tokens, {file, slots, location})` --
/// because its tokenizer is the CommonMark parser. Here the CommonMark parser
/// is behind a trait and the tag rules are the parser's own, so all of it is one
/// struct.
///
/// The defaults are upstream's library defaults, not the ones its conformance
/// runner uses. That distinction matters: `spec/marktest/index.ts` builds its
/// tokenizer with `allowIndentation: true, allowComments: true`, and neither is
/// a default anywhere.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ParseOptions<'s> {
    /// A name for the document, carried into every location.
    ///
    /// A label, never a path this crate opens: it performs no I/O.
    pub file: Option<&'s str>,
    /// Whether `{% slot "name" %}` is lifted into its parent's slot map.
    pub slots: bool,
    /// Whether nodes carry a [`Location`](crate::ast::Location).
    ///
    /// On by default, and worth switching off for a throwaway parse: a location
    /// borrows rather than copies, so the cost is the struct, not the text.
    pub location: bool,
    /// Whether an HTML comment becomes a `comment` node.
    ///
    /// Off by default, as upstream has it. On, a comment is a node the
    /// transform stage can drop; off, it is literal text, because Markdoc runs
    /// markdown-it with `html: false`.
    pub allow_comments: bool,
    /// URL schemes to reject a tag inside, or [`None`] to skip the check.
    ///
    /// Upstream spells this as two options, `allowLinkValidation` and
    /// `linkValidationOptions.validatedProtocols`. One option holding the list
    /// says the same thing without letting the two disagree. Upstream's default
    /// list, once switched on, is `["http", "https"]`.
    pub validated_protocols: Option<Vec<String>>,
    /// Tags allowed to wrap rows inside a `{% table %}`, or [`None`] for
    /// upstream's default of `["if"]`.
    ///
    /// The table rewrite runs at the end of the parse (see
    /// [`crate::transform::table`]), so this is a parse option
    /// even though the pass it configures is a transform. A tag not named here
    /// that appears between rows is reported as `table-syntax` rather than kept,
    /// because a component wrapping `<tr>` elements produces invalid HTML.
    pub conditional_tags: Option<Vec<String>>,
}

impl<'s> ParseOptions<'s> {
    /// Upstream's library defaults: locations on, everything else off.
    #[must_use]
    pub fn new() -> ParseOptions<'s> {
        ParseOptions {
            file: None,
            slots: false,
            location: true,
            allow_comments: false,
            validated_protocols: None,
            conditional_tags: None,
        }
    }

    /// Name the document.
    #[must_use]
    pub fn file(mut self, file: &'s str) -> ParseOptions<'s> {
        self.file = Some(file);
        self
    }

    /// Lift `{% slot %}` into its parent's slot map.
    #[must_use]
    pub fn slots(mut self, slots: bool) -> ParseOptions<'s> {
        self.slots = slots;
        self
    }

    /// Turn locations off.
    #[must_use]
    pub fn location(mut self, location: bool) -> ParseOptions<'s> {
        self.location = location;
        self
    }

    /// Turn HTML comments into `comment` nodes.
    #[must_use]
    pub fn allow_comments(mut self, allow: bool) -> ParseOptions<'s> {
        self.allow_comments = allow;
        self
    }

    /// Reject tags inside URLs using these schemes.
    #[must_use]
    pub fn validated_protocols(mut self, protocols: Vec<String>) -> ParseOptions<'s> {
        self.validated_protocols = Some(protocols);
        self
    }

    /// Name the tags allowed to wrap rows inside a `{% table %}`.
    #[must_use]
    pub fn conditional_tags(mut self, tags: Vec<String>) -> ParseOptions<'s> {
        self.conditional_tags = Some(tags);
        self
    }
}

/// Parse a document with the bundled tokenizer and default options.
///
/// ```
/// use accent_proust::ast::NodeType;
///
/// let document = accent_proust::parse::parse("# Title {% #intro %}\n");
/// let heading = &document.children[0];
/// assert_eq!(heading.node_type, NodeType::Heading);
/// assert_eq!(heading.get("id").and_then(|value| match value {
///     accent_proust::ast::Value::String(text) => Some(text.as_str()),
///     _ => None,
/// }), Some("intro"));
/// ```
#[cfg(feature = "pulldown-cmark-tokenizer")]
#[must_use]
pub fn parse(source: &str) -> Node<'_> {
    parse_with(source, &PulldownTokenizer::new(), &ParseOptions::new())
}

/// The document needs more nodes than [`parse_within`] may build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the document has more nodes than the limit")]
#[non_exhaustive]
pub struct NodeLimitExceeded;

/// Parse a document into at most `nodes` nodes, and take the ones it has from
/// `nodes`.
///
/// A node needs several hundred bytes, and one can come from each byte of
/// source. A host that parses text it does not trust bounds the memory of the
/// tree with this. One counter for several parses bounds them together; a host
/// that drops a tree can add its nodes again.
///
/// The parse stops when it has built more nodes than the limit, so the tree
/// never uses the memory. A few nodes that it builds aren't in the tree, for
/// example the label of an image, which becomes the `alt` attribute. They
/// count for the limit, but the parse doesn't take them from `nodes`.
///
/// Bound the length of `source` too: the limit doesn't count the events of the
/// tokenizer, or the text, the attributes, the errors, and the annotations
/// that a node holds. They need up to about 200 bytes for each byte of source,
/// and one thing doesn't depend on the length: pulldown-cmark fills short table
/// rows with empty cells, up to 262,144 of them in each run of Markdown between
/// two tags. Those are nodes, but their events come before the limit counts.
///
/// ```
/// # #[cfg(feature = "pulldown-cmark-tokenizer")] {
/// use accent_proust::parse::{ParseOptions, PulldownTokenizer, parse_within};
///
/// let (tokenizer, options) = (PulldownTokenizer::new(), ParseOptions::new());
/// let mut nodes = 6;
/// // A document, a paragraph, an inline, and a text.
/// assert!(parse_within("one\n", &tokenizer, &options, &mut nodes).is_ok());
/// assert_eq!(nodes, 2);
/// assert!(parse_within("two\n", &tokenizer, &options, &mut nodes).is_err());
/// # }
/// ```
///
/// # Errors
///
/// [`NodeLimitExceeded`] when the parse builds more nodes. `nodes` then stays as
/// it was.
pub fn parse_within<'s>(
    source: &'s str,
    tokenizer: &dyn Tokenizer,
    options: &ParseOptions<'s>,
    nodes: &mut usize,
) -> Result<Node<'s>, NodeLimitExceeded> {
    let mut document = build(source, tokenizer, options, *nodes).ok_or(NodeLimitExceeded)?;
    // The rewrite adds a few nodes to a table, and drops some.
    rewrite_tables(&mut document, options);
    *nodes = nodes
        .checked_sub(1 + document.walk().count())
        .ok_or(NodeLimitExceeded)?;
    Ok(document)
}

/// Parse a document.
///
/// The tokenizer is a parameter rather than a type parameter so that a host can
/// choose one at run time and so that this function stays object-safe to call
/// from a trait object. Parsing allocates a masked copy of `source`, which is
/// what keeps a tag's internals out of the CommonMark parse; see
/// [`segment`](self) for why that is the mechanism.
#[must_use]
pub fn parse_with<'s>(
    source: &'s str,
    tokenizer: &dyn Tokenizer,
    options: &ParseOptions<'s>,
) -> Node<'s> {
    // Without a limit there is always a document.
    let mut document = build(source, tokenizer, options, usize::MAX)
        .unwrap_or_else(|| Node::new(NodeType::Document));
    rewrite_tables(&mut document, options);
    document
}

fn rewrite_tables(document: &mut Node<'_>, options: &ParseOptions<'_>) {
    // Upstream runs its transform list here, at the end of `parser()`, and the
    // list has exactly one member. Running it inside the parse rather than
    // leaving it to the caller is what makes `{% table %}` a table for every
    // stage above -- the validator reports `table-syntax` on the rewritten tree,
    // and the formatter reprints one.
    let conditional: Vec<&str> = match &options.conditional_tags {
        Some(tags) => tags.iter().map(String::as_str).collect(),
        None => transform::table::DEFAULT_CONDITIONAL_TAGS.to_vec(),
    };
    transform::table::apply(document, &conditional);
}

/// How many times [`build`] segments a document before it puts no comment
/// that spans lines on one.
///
/// A pass is needed only when the tokenizer read a comment put on one line as
/// code; the next pass refuses it, with every comment it would have taken in
/// from the same code block. A document rarely needs a second pass, and a
/// third needs a code block whose extent changes with the comments refused
/// before it. The bound keeps a document built to need more linear.
const COMMENT_PASSES: usize = 4;

/// Segment and build the document with at most `limit` nodes, refusing every
/// comment block the tokenizer does not read as one HTML block line
/// ([`CommentLines`]).
///
/// [`CommentLines`]: segment::CommentLines
fn build<'s>(
    source: &'s str,
    tokenizer: &dyn Tokenizer,
    options: &ParseOptions<'s>,
    limit: usize,
) -> Option<Node<'s>> {
    let mut refused = Vec::new();
    let mut code = None;
    // One for the parse, so that reading again for comments has no new one.
    let mut budget = document::reread_budget(source.len());
    for _ in 0..COMMENT_PASSES {
        let spanning = segment::CommentLines::Except {
            refused: &refused,
            code: code.as_deref().unwrap_or_default(),
        };
        let segmentation = segment::segment_with(source, options.allow_comments, &spanning);
        let mut misplaced = Vec::new();
        let built = document::Builder::new(source, options, limit).run(
            &segmentation,
            tokenizer,
            &mut misplaced,
            &mut budget,
        )?;
        if misplaced.is_empty() {
            return Some(built);
        }
        refused.extend(misplaced);
        refused.sort_unstable();
        if code.is_none() {
            code = Some(code_blocks(source, tokenizer, options));
        }
    }
    // No comment is on one line, so none can be misplaced.
    let segmentation = segment::segment_with(
        source,
        options.allow_comments,
        &segment::CommentLines::Never,
    );
    document::Builder::new(source, options, limit).run(
        &segmentation,
        tokenizer,
        &mut Vec::new(),
        &mut budget,
    )
}

/// Where the tokenizer reads a code block when no comment block that spans
/// lines is put on one, in source order: where [`build`] takes the code that
/// a refused comment is in to end.
fn code_blocks(
    source: &str,
    tokenizer: &dyn Tokenizer,
    options: &ParseOptions<'_>,
) -> Vec<Range<usize>> {
    let segmentation = segment::segment_with(
        source,
        options.allow_comments,
        &segment::CommentLines::Never,
    );
    let mut out = Vec::new();
    for block in &segmentation.blocks {
        let segment::Block::Markdown(run) = block else {
            continue;
        };
        let text = segmentation.masked.get(run.clone()).unwrap_or("");
        out.extend(
            tokenizer
                .tokenize(text)
                .into_iter()
                .filter_map(|(event, span)| {
                    matches!(event, Event::Start(Container::CodeBlock { .. }))
                        .then(|| run.start + span.start..run.start + span.end)
                }),
        );
    }
    out
}
