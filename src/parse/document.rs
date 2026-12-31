//! Lifting segments and CommonMark events into the document tree.
//!
//! Ports upstream `src/parser.ts`. That file walks a flat markdown-it token
//! stream with a stack of open nodes; this one walks a flat [`Event`] stream
//! with the same stack, plus the block-level tags the segmenter took out first.
//! The node shapes are upstream's, because the conformance corpus and the
//! schemas above both name them.
//!
//! # Six places this is not a straight transliteration
//!
//! - **The `inline` node is synthesised, not received.** markdown-it emits an
//!   `inline` token inside every block that has inline content, and marks the
//!   paragraph tokens of a tight list item hidden so the item's child *is* that
//!   token. pulldown-cmark has no such event. So an `inline` node is opened
//!   lazily, on the first inline-level event inside a block, and closed when the
//!   block closes. One rule reproduces both shapes, `paragraph > inline > text`
//!   and `item > inline > text`. Inside a block tag in a tight item it opens a
//!   paragraph too, because markdown-it hides only the item's own paragraphs.
//! - **Markers are read back from the source.** markdown-it puts `*` or `**` in
//!   `token.markup`; no pulldown-cmark event carries it. Container ranges cover
//!   their delimiters, so the marker is the first byte or two of the span. This
//!   is the borrow in [`Location`](crate::ast::Location) earning its place.
//! - **Setext headings are tokenized again.** Upstream disables markdown-it's
//!   `lheading` rule, so `Testing\n-------` is a paragraph followed by a
//!   thematic break. pulldown-cmark has no such switch, but a setext heading is
//!   recognisable in its output -- its span covers more than one line -- so
//!   [`undo_setext`] rewrites the underline so that it cannot be one, and the
//!   run is tokenized again. Raw HTML is undone the same way: upstream runs
//!   markdown-it with `html: false`, so `<a href="{% $y %}">` is text with a
//!   tag in it and an HTML block is markdown, and [`undo_html`] overwrites
//!   their `<` so that they read so here too. The sibling case, upstream's
//!   disabled `code` rule, is *not* recoverable that way, and is
//!   `DIVERGENCES.md` entry 11.
//! - **A fence's content is literal by default.** `DIVERGENCES.md` entry 1
//!   inverts upstream: a fence opts *in* to tag processing with
//!   `{% process=true %}` rather than out of it.
//! - **A block tag inside a container arrives as HTML.** The segmenter masks it
//!   as a processing instruction so that the tokenizer places it (see
//!   [`segment`](super::segment)). An HTML block, inline HTML, or a line of an
//!   indented code block that starts with one is turned back into the tag.
//! - **A link to an unsafe URL is text.** markdown-it refuses a `javascript:`
//!   destination and its like before the link exists; pulldown-cmark has no
//!   such check and reports the link. So the parser refuses it instead, and
//!   writes the link's syntax out as text around its content.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::Range;

use crate::ast::{AttributeLocation, Lines, Location, Node, NodeType, ValidationError, Value};
use crate::grammar::{Attribute, AttributeSpan, TagItem, parse_tag_spanned};
use crate::parse::ParseOptions;
use crate::parse::annotate::annotate;
use crate::parse::scan::{CLOSE, OPEN, TagEnds, contains_markdoc_tag_in_url, find_tag_end};
use crate::parse::segment::{Block, Segmentation, TagSpan};
use crate::parse::tokenizer::{Alignment, Container, ContainerKind, Event, Spanned, Tokenizer};

/// A fenced or indented code block being accumulated.
///
/// A fence node cannot be built when it opens: its `content` attribute is
/// everything between the delimiters, and whether it has children depends on an
/// annotation in its info string that is only meaningful once the content is
/// known. So the events are collected and the node is built at the close.
struct Fence {
    span: Range<usize>,
    info: Option<String>,
    content: String,
    content_start: Option<usize>,
    /// Where the last line with content ends.
    content_end: usize,
    /// Where the parts of `content` are in the source.
    places: Places,
    /// Whether this is the part of an indented code block after a tag that
    /// split it, whose span is the lines it ends up holding.
    split: bool,
}

/// Where the parts of a fence's content are in the source.
///
/// A fence in a quote or a list item has the container's marker or indentation
/// before each line, and the content has not. So the content is one part of the
/// source only when no container is around the fence.
#[derive(Default)]
struct Places {
    parts: Vec<Part>,
    /// The length of the content.
    len: usize,
}

/// One part of a fence's content that is also one part of the source.
struct Part {
    /// Where it starts in the content.
    start: usize,
    /// Where it is in the source. It can be shorter there than in the content:
    /// a tab that is partly indentation leaves spaces.
    source: Range<usize>,
}

impl Places {
    /// Record that the next `len` bytes of the content are at `source`.
    fn push(&mut self, len: usize, source: Range<usize>) {
        let start = self.len;
        self.len += len;
        if let Some(last) = self.parts.last_mut()
            && last.source.end == source.start
            && start - last.start == last.source.len()
        {
            last.source.end = source.end;
        } else {
            self.parts.push(Part { start, source });
        }
    }

    /// The index of the part that holds the byte at `offset`.
    fn part(&self, offset: usize) -> usize {
        self.parts
            .partition_point(|part| part.start <= offset)
            .saturating_sub(1)
    }

    /// The place in the source of the byte at `offset`, or the end of its part
    /// when the source has no such byte.
    fn place(&self, offset: usize) -> usize {
        self.parts.get(self.part(offset)).map_or(offset, |part| {
            (part.source.start + (offset - part.start)).min(part.source.end)
        })
    }

    /// The source of a range of the content that is not empty.
    fn span(&self, range: &Range<usize>) -> Range<usize> {
        let last = range.end.saturating_sub(1);
        let limit = self
            .parts
            .get(self.part(last))
            .map_or(range.end, |part| part.source.end);
        self.place(range.start)..(self.place(last) + 1).min(limit)
    }

    /// The source between the parts that `range` of the content runs over.
    fn gaps(&self, range: &Range<usize>) -> impl Iterator<Item = Range<usize>> {
        let parts = self.part(range.start)..=self.part(range.end.saturating_sub(1));
        self.parts
            .get(parts)
            .unwrap_or_default()
            .windows(2)
            .filter_map(|pair| match pair {
                [part, next] => Some(part.source.end..next.source.start),
                _ => None,
            })
    }
}

/// A link or image the tokenizer has opened and not yet closed.
struct OpenLink {
    /// Where its text ends so far. A destination and a title follow the text,
    /// so only a tag past this point can be one of theirs. Only the innermost
    /// link follows the events; [`Builder::close_link`] hands its end on.
    text_end: usize,
    /// Whether its destination is unsafe, so that its syntax is text and its
    /// content belongs to the run around it.
    refused: bool,
    /// Where the definition a reference link resolves to is written, when the
    /// tokenizer reports it. Its destination and title come from there.
    definition: Option<Range<usize>>,
    /// Whether it is an autolink, `<...>`, whose text is literal: no escape
    /// and no tag in it is one.
    autolink: bool,
    /// Whether it is an image, or in one.
    in_image: bool,
}

impl OpenLink {
    /// A link or image that is one, whose text starts at `start`.
    fn opened(start: usize, autolink: bool) -> OpenLink {
        OpenLink {
            text_end: start,
            refused: false,
            definition: None,
            autolink,
            in_image: false,
        }
    }

    /// A link or image refused as text, whose syntax so far ends at `end`.
    fn refused(end: usize) -> OpenLink {
        OpenLink {
            text_end: end,
            refused: true,
            definition: None,
            autolink: false,
            in_image: false,
        }
    }
}

/// Builds one document.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag tracks a different structure the tokenizer does not \
              report: the table head, the synthesised `tbody`, a synthesised \
              paragraph and a split one; none is a state of another"
)]
pub(crate) struct Builder<'s, 'o> {
    source: &'s str,
    lines: Lines<'s>,
    options: &'o ParseOptions<'s>,
    /// Open nodes, innermost last. Never empty: the document is at the bottom.
    stack: Vec<Node<'s>>,
    /// How many nodes the parse may build.
    limit: usize,
    /// How many nodes were attached to another one, also when a later step
    /// took them out again.
    attached: usize,
    /// Whether the parse built more than `limit` nodes. From then on no node
    /// is kept, and [`Builder::run`] ends.
    over: bool,
    /// Index in [`Builder::stack`] of the block that owns the open inline run.
    ///
    /// Upstream threads this through `handleToken` as `inlineParent`. It is what
    /// makes `# Title {% #id %}` set `id` on the heading rather than on the text
    /// beside it, and what makes an annotation with no inline run above it the
    /// `no-inline-annotations` error.
    inline_parent: Option<usize>,
    /// The source span of the open inline run, for link validation.
    inline_span: Option<Range<usize>>,
    fence: Option<Fence>,
    /// Consecutive block-level HTML events, waiting to be read as one thing.
    ///
    /// pulldown-cmark reports an HTML block a line at a time. A comment is only
    /// a comment as a whole, so the lines are gathered and decided together.
    html_block: Option<Range<usize>>,
    /// Column alignments of the innermost open table.
    alignments: Vec<Alignment>,
    /// Which column the next cell is.
    column: usize,
    /// Whether the open row is in the header.
    in_head: bool,
    /// Whether a synthesised `tbody` is open.
    in_body: bool,
    /// Whether the open inline run sits in a paragraph synthesised for it.
    wrapped: bool,
    /// Whether the tokenizer's open paragraph was split at a tag, so that what
    /// follows the tag goes into a paragraph of its own.
    resumed: bool,
    /// Whether the last event opened a link or an image, which is then the
    /// one a [`Event::LinkDefinition`] that follows belongs to.
    link_just_opened: bool,
    /// The end of the last tag emitted before its span was over.
    ///
    /// A tag that spans lines reaches the parser as several events: a text run
    /// or an HTML block, a line at a time. The first emits the tag; the rest
    /// carry its masked body, and every content event before this offset is
    /// dropped. Containers still open and close, so the stack stays balanced.
    skip_to: usize,
    /// Every open link or image, innermost last.
    links: Vec<OpenLink>,
    /// How many table cells are on the stack.
    cells: usize,
    /// How many list items are on the stack.
    items: usize,
    /// The last run [`Builder::continuation_column`] was asked about, and its
    /// answer.
    run_column: Option<(usize, usize)>,
    /// Where each open block container's span ends, innermost last.
    ///
    /// An inline tag that runs past the end of its block is not a tag: upstream
    /// parses inline content one block at a time, so its `{%` is text there.
    ends: Vec<usize>,
    /// The comment blocks of the run being built, as [`comment_blocks`]
    /// finds them, when comments are nodes. The undo pass kept the same ones.
    comments: Vec<Range<usize>>,
}

impl<'s, 'o> Builder<'s, 'o> {
    pub(crate) fn new(
        source: &'s str,
        options: &'o ParseOptions<'s>,
        limit: usize,
    ) -> Builder<'s, 'o> {
        Builder {
            source,
            lines: Lines::new(source),
            options,
            stack: vec![Node::new(NodeType::Document)],
            limit,
            attached: 0,
            // The document itself is a node.
            over: limit == 0,
            inline_parent: None,
            inline_span: None,
            fence: None,
            html_block: None,
            alignments: Vec::new(),
            column: 0,
            in_head: false,
            in_body: false,
            wrapped: false,
            resumed: false,
            link_just_opened: false,
            skip_to: 0,
            links: Vec::new(),
            cells: 0,
            items: 0,
            run_column: None,
            ends: Vec::new(),
            comments: Vec::new(),
        }
    }

    /// Walk the segmentation and produce the document node, or `None` at the
    /// first node past the limit.
    ///
    /// When a comment block the segmenter put on one line is not one HTML
    /// block line to the tokenizer, where its `<!--` is goes in `misplaced`,
    /// for the segmenter to refuse ([`CommentLines`]); the tokenizer has put
    /// the line in a code block, where its line breaks are content. The
    /// document is then incomplete, and the caller segments again. Every run
    /// is still tokenized, so that one pass finds every such comment.
    ///
    /// [`CommentLines`]: crate::parse::segment::CommentLines
    pub(crate) fn run(
        mut self,
        segmentation: &Segmentation,
        tokenizer: &dyn Tokenizer,
        misplaced: &mut Vec<usize>,
        budget: &mut usize,
    ) -> Option<Node<'s>> {
        for block in &segmentation.blocks {
            match block {
                Block::Markdown(range) => {
                    let text = segmentation.masked.get(range.clone()).unwrap_or("");
                    // Each pass turns at least one underline-shaped line
                    // into one that is not, or one `<` of raw HTML into text,
                    // so they end. One underline can uncover the next, though,
                    // so many need as many passes, up to the budget.
                    let mut rewritten: Option<String> = None;
                    let mut sentinels = None;
                    // Where the first reading that the budget refused would
                    // have changed the run.
                    let mut left = None;
                    let events = loop {
                        let buffer = rewritten.as_deref().unwrap_or(text);
                        let events = tokenizer.tokenize(buffer);
                        // Sentinels are picked once, and only for a run that
                        // has a heading or raw HTML to look at.
                        if sentinels.is_none()
                            && events.iter().any(|(event, _)| {
                                matches!(
                                    event,
                                    Event::Start(Container::Heading { .. })
                                        | Event::Html(_)
                                        | Event::InlineHtml(_)
                                )
                            })
                        {
                            sentinels = Some(Sentinels::for_run(text));
                        }
                        let next = sentinels.and_then(|sentinels| {
                            let setext = undo_setext(buffer, &events, sentinels);
                            let keeps = Keeps {
                                span: |span: &Range<usize>| {
                                    let span = range.start + span.start..range.start + span.end;
                                    self.keeps_html(&span, segmentation)
                                },
                                mask: |at: usize| {
                                    is_mask_start(&segmentation.tags, range.start + at)
                                },
                                comments: self.options.allow_comments,
                            };
                            undo_html(setext, buffer, &events, sentinels, &keeps)
                        });
                        match next {
                            Some(next) if next.len() <= *budget => {
                                *budget -= next.len();
                                rewritten = Some(next);
                            }
                            Some(next) => {
                                left = buffer.bytes().zip(next.bytes()).position(|(a, b)| a != b);
                                break events;
                            }
                            None => break events,
                        }
                    };
                    misplaced.extend(misplaced_comments(&segmentation.comments, range, &events));
                    if !misplaced.is_empty() {
                        continue;
                    }
                    if let Some(at) = left {
                        self.budget_exceeded(range.start + at);
                    }
                    let buffer = rewritten.as_deref().unwrap_or(text);
                    self.keep_comments(buffer, &events, range.start);
                    let mut row_comments = RowComments::default();
                    for (event, span) in events {
                        self.within_limit()?;
                        if self.options.allow_comments
                            && let Some(buffer) = &rewritten
                            && let Event::Text(_) = event
                        {
                            let at = RowText {
                                text,
                                buffer,
                                run: range.start,
                                span: &span,
                            };
                            if self.row_text(&at, &mut row_comments, segmentation) {
                                continue;
                            }
                        }
                        let event = match (&rewritten, sentinels) {
                            (Some(buffer), Some(sentinels)) => {
                                let written = Rewrite {
                                    buffer,
                                    original: text,
                                    sentinels,
                                };
                                written.restore(event, &span)
                            }
                            _ => event,
                        };
                        let span = range.start + span.start..range.start + span.end;
                        self.event(&event, span, segmentation);
                    }
                }
                Block::Tag(_) if !misplaced.is_empty() => {}
                Block::Tag(span) => {
                    // A raw-HTML block that ends right before a tag belongs
                    // where it was written. Flushed only at the next markdown
                    // event, it would attach to whichever node is open then:
                    // the tag that follows, the parent after a closing tag,
                    // the branch after `{% else /%}`.
                    self.flush_html_block();
                    self.close_inline();
                    self.tag(span, false);
                }
            }
            self.within_limit()?;
        }
        self.finish()
    }

    /// Close every node still open, marking each as missing its closing tag.
    fn finish(mut self) -> Option<Node<'s>> {
        self.flush_html_block();
        self.close_inline();
        while self.stack.len() > 1 {
            let mut node = self.pop();
            let name = node.name().to_string();
            node.errors.push(ValidationError::missing_closing(&name));
            self.attach(node);
        }
        let mut document = self
            .stack
            .pop()
            .unwrap_or_else(|| Node::new(NodeType::Document));
        document.shrink();
        self.within_limit()?;
        Some(document)
    }

    // ---- the stack -------------------------------------------------------

    fn top(&mut self) -> &mut Node<'s> {
        // The document is never popped, so this is never empty. Re-establishing
        // the invariant rather than indexing blindly keeps the promise that no
        // path in this crate panics on arbitrary input.
        if self.stack.is_empty() {
            self.stack.push(Node::new(NodeType::Document));
        }
        let last = self.stack.len() - 1;
        match self.stack.get_mut(last) {
            Some(node) => node,
            // Unreachable: the stack was just made non-empty. Returning a
            // scratch node would need a place to put it, so this leans on the
            // push above instead.
            None => unreachable!("the stack is non-empty"),
        }
    }

    fn open(&mut self, node: Node<'s>) {
        if !self.over {
            self.cells += usize::from(is_cell(&node));
            self.items += usize::from(node.node_type == NodeType::Item);
            self.stack.push(node);
            self.count(0);
        }
    }

    /// Keep where the comment blocks of the run at `start` are, when comments
    /// are nodes. `buffer` is what `events` were read from.
    fn keep_comments(&mut self, buffer: &str, events: &[Spanned<'_>], start: usize) {
        self.comments = if self.options.allow_comments {
            comment_blocks(buffer, events)
                .into_iter()
                .map(|span| start + span.start..start + span.end)
                .collect()
        } else {
            Vec::new()
        };
    }

    /// Say on the document that the budget for reading again ran out before
    /// the run was done, with `at`, the first byte that stayed as it was.
    fn budget_exceeded(&mut self, at: usize) {
        let location = self.locate(at..at + 1);
        if let Some(document) = self.stack.first_mut() {
            let error = ValidationError::reading_budget_exceeded().at(location);
            document.errors.push(error);
        }
    }

    /// `None` when the document has too many nodes, to end the parse.
    fn within_limit(&self) -> Option<()> {
        (!self.over).then_some(())
    }

    /// Count `attached` more nodes, and say whether the document may have
    /// them. An open node counts too, for as long as it is on the stack.
    fn count(&mut self, attached: usize) -> bool {
        self.attached = self.attached.saturating_add(attached);
        self.over |= self.attached.saturating_add(self.stack.len()) > self.limit;
        !self.over
    }

    fn pop(&mut self) -> Node<'s> {
        if self.stack.len() > 1
            && let Some(node) = self.stack.pop()
        {
            self.cells -= usize::from(is_cell(&node));
            self.items -= usize::from(node.node_type == NodeType::Item);
            node
        } else {
            Node::new(NodeType::Node)
        }
    }

    /// Attach a finished node to whatever is open above it.
    ///
    /// A `{% slot "name" %}` goes into the parent's slot map instead of its
    /// children, which keeps a tag's ordinary content separable from its named
    /// regions. Upstream decides this when the node is created; here nodes are
    /// attached when they close, so the decision moves with them.
    fn attach(&mut self, mut node: Node<'s>) {
        if self.merge_text(&node) || !self.count(1) {
            return;
        }
        node.shrink();
        if self.options.slots
            && node.tag.as_deref() == Some("slot")
            && let Some(Value::String(name)) = node.get("primary")
        {
            let name = name.clone();
            self.top().slots.insert(name, node);
            return;
        }
        self.top().push(node);
    }

    /// Fold a text node into the text node before it, if there is one.
    ///
    /// markdown-it does this twice: the inline rule `fragments_join` merges
    /// adjacent text after emphasis is resolved, and the core rule `text_join`
    /// turns escapes and entities (`text_special`) into text and merges them
    /// with their neighbours. Before markdown-it 13 both were one inline rule,
    /// `text_collapse`. The result is observable: the corpus compares
    /// renderable trees, so two text children where upstream has one is a
    /// failed case even though the rendered HTML is identical. pulldown-cmark splits a run at every backslash escape,
    /// entity and unrecognised `<`, so without this a document with `\*` in it
    /// has a different tree shape from upstream's.
    ///
    /// Only plain strings merge. A text node whose `content` is a variable came
    /// from a tag, not from a text run, and upstream does not merge those either
    /// -- its token is a `variable` until the parser renames it, and both
    /// rules have already run by then.
    fn merge_text(&mut self, node: &Node<'s>) -> bool {
        if node.node_type != NodeType::Text
            || !node.errors.is_empty()
            || !matches!(node.get("content"), Some(Value::String(_)))
        {
            return false;
        }
        let Some(Value::String(addition)) = node.get("content") else {
            return false;
        };
        let addition = addition.clone();
        let end = node.location.map(|location| location.end);
        let text_end = node.location.map(|location| location.span().end);
        let source = self.source;
        let previous = self.top().children.last_mut();
        let Some(previous) = previous else {
            return false;
        };
        if previous.node_type != NodeType::Text || previous.inline != node.inline {
            return false;
        }
        let Some(Value::String(existing)) = previous.attributes.get_mut("content") else {
            return false;
        };
        existing.push_str(&addition);
        if let (Some(location), Some(end), Some(text_end)) = (&mut previous.location, end, text_end)
        {
            location.end = end;
            location.text = source.get(location.start.offset..text_end).unwrap_or("");
        }
        true
    }

    // ---- inline runs -----------------------------------------------------

    /// Open the synthesised `inline` node, unless one is already open.
    ///
    /// Inline content directly inside a block tag gets a paragraph around it
    /// as well. The tokenizer leaves the paragraph out because the list item
    /// the tag sits in is tight; markdown-it hides only the paragraphs that are
    /// the item's own children, so one inside the tag stays.
    fn open_inline(&mut self, span: &Range<usize>) {
        self.extend_inline_span(span);
        if self.inline_parent.is_some() {
            return;
        }
        let in_tag = {
            let top = self.top();
            top.node_type == NodeType::Tag && !top.inline
        };
        if in_tag || self.resumed {
            let paragraph = self.node(NodeType::Paragraph, span.clone());
            self.open(paragraph);
            self.wrapped = true;
        }
        let owner = self.stack.len() - 1;
        let mut node = Node::new(NodeType::Inline);
        node.lines = self.top().lines.clone();
        self.open(node);
        self.inline_parent = Some(owner);
    }

    fn extend_inline_span(&mut self, span: &Range<usize>) {
        self.inline_span = Some(match self.inline_span.take() {
            Some(open) => open.start.min(span.start)..open.end.max(span.end),
            None => span.clone(),
        });
    }

    /// Close the inline run, and everything opened inside it.
    ///
    /// An inline tag left unclosed at the end of a paragraph unwinds here rather
    /// than leaking into the next block, which is what markdown-it's separate
    /// inline pass gives upstream for free.
    fn close_inline(&mut self) {
        let span = self.inline_span.take();
        if self.inline_parent.take().is_none() {
            return;
        }
        while self.stack.len() > 1 {
            let is_inline = self.top().node_type == NodeType::Inline;
            let mut node = self.pop();
            if is_inline {
                if let Some(span) = &span {
                    self.validate_links(&mut node, span);
                }
                if std::mem::take(&mut self.wrapped) {
                    let mut paragraph = self.pop();
                    if let Some(span) = span {
                        paragraph.lines = self.line_pair(&span);
                        node.lines.clone_from(&paragraph.lines);
                        if self.options.location {
                            paragraph.location = Some(self.locate(span));
                        }
                    }
                    node.shrink();
                    paragraph.push(node);
                    self.count(1);
                    self.attach(paragraph);
                    return;
                }
                self.attach(node);
                return;
            }
            let name = node.name().to_string();
            node.errors.push(ValidationError::missing_closing(&name));
            self.attach(node);
        }
    }

    /// Upstream's link plugin, which is off by default.
    ///
    /// It reads the raw text of an inline run rather than a parsed link, because
    /// the interesting cases are the ones that do not parse as a link: a space
    /// inside `{% ... %}` ends a destination, so `[a](https://{% $x %})` is not a
    /// link at all, and it is still a URL with a variable in it.
    fn validate_links(&self, node: &mut Node<'s>, span: &Range<usize>) {
        let Some(protocols) = &self.options.validated_protocols else {
            return;
        };
        let protocols: Vec<&str> = protocols.iter().map(String::as_str).collect();
        if contains_markdoc_tag_in_url(self.slice(span), &protocols) {
            node.errors.push(ValidationError::href_format_invalid());
        }
    }

    // ---- node construction -----------------------------------------------

    /// A node of `node_type` covering `span`, located and line-mapped.
    fn node(&mut self, node_type: NodeType, span: Range<usize>) -> Node<'s> {
        let mut node = Node::new(node_type);
        node.inline = self.inline_parent.is_some();
        node.lines = self.line_pair(&span);
        if self.options.location {
            node.location = Some(self.locate(span));
        }
        node
    }

    fn locate(&self, span: Range<usize>) -> Location<'s> {
        self.lines.locate(span, self.options.file)
    }

    /// Translate attribute spans out of tag-body coordinates into the document's.
    ///
    /// `base` is where the parsed body starts in the source. This is the same
    /// translation a parse error gets a few lines below: the grammar counts from
    /// the trimmed body it was handed and knows nothing of the document around
    /// it.
    ///
    /// Empty when locations are switched off, so the result is either empty or
    /// one entry per span -- which is the invariant
    /// [`Node::annotation_locations`](crate::ast::Node::annotation_locations)
    /// promises its readers.
    fn attribute_locations(
        &self,
        spans: &[AttributeSpan],
        base: usize,
    ) -> Vec<AttributeLocation<'s>> {
        if !self.options.location {
            return Vec::new();
        }
        spans
            .iter()
            .map(|span| AttributeLocation {
                all: self.locate(base + span.all.start..base + span.all.end),
                value: span
                    .value
                    .as_ref()
                    .map(|value| self.locate(base + value.start..base + value.end)),
            })
            .collect()
    }

    /// Upstream's half-open `[first, last + 1]` line pair.
    fn line_pair(&self, span: &Range<usize>) -> Vec<usize> {
        let first = self.lines.position(span.start).line;
        let last = self
            .lines
            .position(span.end.saturating_sub(1).max(span.start))
            .line;
        vec![first, last + 1]
    }

    fn slice(&self, span: &Range<usize>) -> &'s str {
        self.source.get(span.clone()).unwrap_or("")
    }

    fn text_node(&mut self, content: String, span: Range<usize>) -> Node<'s> {
        let mut node = self.node(NodeType::Text, span);
        node.set("content", Value::String(content));
        node
    }

    // ---- tags ------------------------------------------------------------

    /// Turn one `{% ... %}` into whatever it means.
    ///
    /// `inline` says where it was found. It decides the `inline` flag and
    /// nothing else: the four things a tag body can be are the same in both
    /// positions.
    fn tag(&mut self, span: &TagSpan, inline: bool) {
        let body = self.body(span);
        let trimmed = body.trim();
        // The grammar is handed a trimmed body, as upstream's tokenizer hands
        // it one. Its error offsets are relative to that, so translating them
        // back to the document costs the leading whitespace that was cut.
        let body_start = span.inner.start + (body.len() - body.trim_start().len());

        match parse_tag_spanned(trimmed) {
            Ok((
                TagItem::TagOpen {
                    name,
                    attributes,
                    self_closing,
                },
                spans,
            )) => {
                let mut node = self.node(NodeType::Tag, span.outer.clone());
                node.inline = inline;
                node.tag = Some(name);
                node.lines = span.lines.to_vec();
                let locations = self.attribute_locations(&spans, body_start);
                annotate(&mut node, &attributes);
                node.annotation_locations = locations;
                if self_closing {
                    self.attach(node);
                } else {
                    self.open(node);
                }
            }
            Ok((TagItem::TagClose { name }, _)) => self.close_tag(&name, span, inline),
            Ok((TagItem::Annotation { attributes }, spans)) => {
                self.annotation(&attributes, &spans, body_start, span);
            }
            Ok((TagItem::Variable(value), _)) => {
                // Upstream maps the `variable` token type onto `text`, whose
                // `content` attribute then holds a value rather than a string.
                let mut node = self.node(NodeType::Text, span.outer.clone());
                node.inline = inline;
                node.set("content", value);
                self.attach(node);
            }
            Err(error) => {
                let mut node = self.node(NodeType::Error, span.outer.clone());
                node.inline = inline;
                let start = body_start + error.start();
                let end = (body_start + error.end()).max(start);
                let location = self.locate(start..end);
                node.errors
                    .push(ValidationError::parse_error(error.message()).at(location));
                self.attach(node);
            }
        }
    }

    /// A tag's body as the grammar reads it: the source, with the quote markers
    /// of its continuation lines blanked.
    ///
    /// Blanking rather than removing keeps every offset in the body an offset
    /// into the document, which is what error and attribute locations are
    /// computed from.
    fn body(&self, span: &TagSpan) -> Cow<'s, str> {
        let raw = self.slice(&span.inner);
        if span.quote_markers.is_empty() {
            return Cow::Borrowed(raw);
        }
        let mut bytes = raw.as_bytes().to_vec();
        for marker in &span.quote_markers {
            if let Some(byte) = marker
                .checked_sub(span.inner.start)
                .and_then(|offset| bytes.get_mut(offset))
            {
                *byte = b' ';
            }
        }
        // Only ASCII `>` was replaced, and by an ASCII space.
        Cow::Owned(String::from_utf8(bytes).unwrap_or_else(|_| raw.to_string()))
    }

    /// Emit a tag that the tokenizer may report over several events, and drop
    /// the rest of them.
    fn emit_spanning(&mut self, tag: &TagSpan, inline: bool) {
        self.tag(tag, inline);
        self.skip_to = self.skip_to.max(tag.outer.end);
    }

    /// Open a link or image, in an image if the one around it is.
    fn open_link(&mut self, mut link: OpenLink) {
        link.in_image |= self.in_image();
        self.links.push(link);
        self.link_just_opened = true;
    }

    /// Close the innermost link or image. Its text is text of the one around
    /// it, too.
    fn close_link(&mut self) -> Option<OpenLink> {
        let link = self.links.pop()?;
        if let Some(outer) = self.links.last_mut() {
            outer.text_end = outer.text_end.max(link.text_end);
        }
        Some(link)
    }

    fn in_image(&self) -> bool {
        self.links.last().is_some_and(|link| link.in_image)
    }

    /// Put back the tags in a link's or an image's destination and title.
    ///
    /// The tokenizer built both from masked text. They follow the link text, so
    /// only the tags between its end and the end of the link are theirs. An
    /// autolink, `<...>`, is the exception: its destination *is* its text.
    ///
    /// The node is the innermost open link or image, which is not always the top
    /// of the stack: an inline tag left open in the link text is above it.
    fn restore_destination(&mut self, span: &Range<usize>, segmentation: &Segmentation) {
        let link = self.close_link();
        let text_end = link.as_ref().map_or(span.start, |link| link.text_end);
        let autolink = link.as_ref().is_some_and(|link| link.autolink);
        let after = if let Some(definition) = link.and_then(|link| link.definition) {
            definition
        } else if autolink {
            span.clone()
        } else {
            text_end.min(span.end)..span.end
        };
        if !overlaps(&segmentation.tags, &after) {
            return;
        }
        let Some(index) = self
            .stack
            .iter()
            .rposition(|node| matches!(node.node_type, NodeType::Link | NodeType::Image))
        else {
            return;
        };
        let Some(node) = self.stack.get(index) else {
            return;
        };
        // In source order: the destination is written before the title.
        let (names, mut values): (Vec<&str>, Vec<String>) = ["href", "src", "title"]
            .into_iter()
            .filter_map(|name| match node.get(name) {
                Some(Value::String(value)) => Some((name, value.clone())),
                _ => None,
            })
            .unzip();
        self.unmask(&mut values, &after, segmentation);
        if let Some(node) = self.stack.get_mut(index) {
            for (name, value) in names.into_iter().zip(values) {
                node.set(name, Value::String(value));
            }
        }
    }

    /// Open a link or image whose destination is unsafe as text instead.
    ///
    /// markdown-it refuses such a link outright, so upstream reads its syntax
    /// as text and its content as part of the run around it. The content still
    /// arrives here inside the link, so only the syntax around it is written
    /// out: the opening `[` or `![` now, and the rest at the link's end.
    ///
    /// An autolink's content is not inline content: `\` is not an escape in
    /// it. Text that is no longer an autolink is, so a refused autolink is read
    /// again as text, whole, and its content events are dropped.
    fn refuse_link(&mut self, span: &Range<usize>, segmentation: &Segmentation) {
        if self.slice(span).starts_with('<') {
            self.open_link(OpenLink::refused(span.end));
            let text = unescape(self.slice(span));
            self.text(&text, span.clone(), &segmentation.tags);
            self.skip_to = self.skip_to.max(span.end);
            return;
        }
        let opening = if self.slice(span).starts_with('!') {
            2
        } else {
            1
        };
        let opening = span.start..(span.start + opening).min(span.end);
        self.open_link(OpenLink::refused(opening.end));
        self.push_source_text(opening);
    }

    /// Put every tag in `span` back into strings the tokenizer built from
    /// masked text.
    ///
    /// A link destination, a title or a fence's info string is not a text run:
    /// the tokenizer builds it, resolving escapes, from text it read masked.
    /// Each tag is found by its masked form one line at a time, because a value
    /// may hold only some lines of a tag that spans several, and a line after
    /// the first without the markers and indentation the tokenizer strips.
    ///
    /// `values` are in source order, and the search only moves forward through
    /// them, so two tags that mask alike each go back where they were written.
    fn unmask(&self, values: &mut [String], span: &Range<usize>, segmentation: &Segmentation) {
        let tags = &segmentation.tags;
        let first = tags.partition_point(|tag| tag.outer.end <= span.start);
        // Where the next line of a tag is looked for: a value, and an offset
        // into it.
        let (mut field, mut from) = (0, 0);
        for tag in tags
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|tag| tag.outer.start < span.end)
        {
            let end = tag.outer.end.min(span.end);
            let mut start = tag.outer.start.max(span.start);
            while start < end {
                let stop = self
                    .source
                    .get(start..end)
                    .and_then(|rest| rest.find('\n'))
                    .map_or(end, |offset| start + offset);
                // Masking keeps a continuation line's container prefix as
                // written. It keeps every space too, but only a prefix's
                // leading `>` and whitespace are dropped by the tokenizer.
                let lead = if start > tag.outer.start {
                    segmentation.masked.get(start..stop).map_or(0, |line| {
                        line.len() - line.trim_start_matches([' ', '\t', '>']).len()
                    })
                } else {
                    0
                };
                if let (Some(masked), Some(written)) = (
                    segmentation.masked.get(start + lead..stop),
                    self.source.get(start + lead..stop),
                ) && masked != written
                    && let Some((index, at)) = values
                        .get(field)
                        .and_then(|value| find_masked(value, from, masked))
                        .map(|at| (field, at))
                        .or_else(|| {
                            (field + 1..values.len()).find_map(|index| {
                                values
                                    .get(index)
                                    .and_then(|value| find_masked(value, 0, masked))
                                    .map(|at| (index, at))
                            })
                        })
                    && let Some(value) = values.get_mut(index)
                {
                    value.replace_range(at..at + masked.len(), written);
                    (field, from) = (index, at + written.len());
                }
                start = stop + 1;
            }
        }
    }

    /// Close the innermost open tag of this name, or record that there is none.
    fn close_tag(&mut self, name: &str, span: &TagSpan, inline: bool) {
        let matches = {
            let top = self.top();
            top.node_type == NodeType::Tag && top.tag.as_deref() == Some(name)
        };
        if matches {
            let mut node = self.pop();
            // Upstream appends the closing token's line pair to the node's, so
            // `lines` ends up `[open_first, open_last, close_first, close_last]`.
            node.lines.extend_from_slice(&span.lines);
            if let Some(open) = node.location {
                node.location = Some(Location {
                    end: self.lines.position(span.outer.end),
                    text: self.slice(&(open.start.offset..span.outer.end)),
                    ..open
                });
            }
            self.attach(node);
            return;
        }
        let mut node = self.node(NodeType::Tag, span.outer.clone());
        node.inline = inline;
        node.tag = Some(name.to_string());
        node.errors.push(ValidationError::missing_opening(name));
        self.attach(node);
    }

    /// Apply a bare `{% #id .cls %}` to the block that owns the inline run.
    ///
    /// The locations are built before the owner is borrowed mutably, because
    /// they read the line index that the borrow would otherwise lock out. They
    /// extend rather than replace: a block can carry more than one annotation,
    /// and every annotation reaching a block is positioned.
    fn annotation(
        &mut self,
        attributes: &[Attribute],
        spans: &[AttributeSpan],
        body_start: usize,
        span: &TagSpan,
    ) {
        // Only an annotation that lands on a block keeps its locations. The
        // error path below never reads them, so a bare annotation with no inline
        // run above it does not pay for the line-table lookups.
        let locations = if self.inline_parent.is_some() {
            self.attribute_locations(spans, body_start)
        } else {
            Vec::new()
        };
        if let Some(owner) = self.inline_parent
            && let Some(node) = self.stack.get_mut(owner)
        {
            annotate(node, attributes);
            node.annotation_locations.extend(locations);
            return;
        }
        let location = self.locate(span.outer.clone());
        let name = self.top().name().to_string();
        self.top()
            .errors
            .push(ValidationError::no_inline_annotations(&name).at(location));
    }

    // ---- events ----------------------------------------------------------

    /// Record where the link that just opened takes its destination and title
    /// from. Only the link the previous event opened can own it: one whose
    /// opening was dropped pushed nothing, and the top would be another.
    fn link_definition(&mut self, span: Range<usize>, segmentation: &Segmentation) {
        if self.link_just_opened
            && let Some(link) = self.links.last_mut()
        {
            link.definition = Some(after_label(&segmentation.masked, span));
        }
    }

    fn event(&mut self, event: &Event<'_>, span: Range<usize>, segmentation: &Segmentation) {
        // Not a position in the stream: where the link that just opened takes
        // its destination and title from.
        if matches!(event, Event::LinkDefinition) {
            self.link_definition(span, segmentation);
            return;
        }
        self.link_just_opened = false;
        match event {
            Event::Start(container) if !is_inline(container.kind()) => self.ends.push(span.end),
            Event::End(kind) if !is_inline(*kind) => {
                self.ends.pop();
            }
            _ => {}
        }
        if self.inside_emitted_tag(event, &span) {
            return;
        }
        if !matches!(
            event,
            Event::End(ContainerKind::Link | ContainerKind::Image)
        ) && let Some(link) = self.links.last_mut()
        {
            link.text_end = link.text_end.max(span.end);
        }
        if !matches!(event, Event::Html(_)) {
            self.flush_html_block();
        }
        // A code block swallows its own text: the content is one attribute, and
        // whether it also has children is decided at the close.
        if self.fence.is_some() {
            match event {
                Event::Text(text) => self.code_text(text, span, &segmentation.tags),
                Event::End(ContainerKind::CodeBlock) => self.close_fence(),
                _ => {}
            }
            return;
        }

        match event {
            Event::Start(container) => self.start(container, span, segmentation),
            Event::End(kind) => self.end(*kind, span, segmentation),
            Event::Text(text) => self.text(text, span, &segmentation.tags),
            Event::Code(_) => {
                self.open_inline(&span);
                let mut content = code_span_content(self.slice(&span));
                if self.in_cell() {
                    content = content.replace("\\|", "|");
                }
                let mut node = self.node(NodeType::Code, span);
                node.set("content", Value::String(content));
                self.attach(node);
            }
            Event::Html(_) => self.html_line(span, segmentation),
            Event::InlineHtml(_) => {
                if let Some(tag) = nested_at(self.source, &segmentation.tags, &span) {
                    if self.begins_line(tag) && self.splittable() {
                        self.split_paragraph(tag);
                    } else {
                        self.open_inline(&span);
                        self.emit_spanning(tag, true);
                    }
                    return;
                }
                self.open_inline(&span);
                let node = self.html_node(span);
                self.attach(node);
            }
            // A run never opens with a soft break. One that would has lost what
            // came before it on its line: the body of a tag, or a tag split
            // off. A hard break can open one, as `\` alone on a paragraph's
            // first line, so it is dropped only at the end of a tag's line.
            Event::SoftBreak if self.inline_parent.is_none() => {}
            Event::HardBreak if self.inline_parent.is_none() && self.ends_tag_line(&span) => {}
            Event::SoftBreak => {
                self.open_inline(&span);
                let node = self.node(NodeType::Softbreak, span);
                self.attach(node);
            }
            Event::HardBreak => {
                self.open_inline(&span);
                let node = self.node(NodeType::Hardbreak, span);
                self.attach(node);
            }
            Event::Rule => {
                self.close_inline();
                let node = self.node(NodeType::Hr, span);
                self.attach(node);
            }
            // Taken at the top of `event`.
            Event::LinkDefinition => {}
        }
    }

    /// One line of an HTML block: a block tag masked as one, or a line of a
    /// block gathered for [`Self::flush_html_block`].
    fn html_line(&mut self, span: Range<usize>, segmentation: &Segmentation) {
        // A comment block's lines are gathered into exactly the block that
        // `comment_blocks` found, and flushed at its last line.
        let comment = self
            .comments
            .get(
                self.comments
                    .partition_point(|block| block.end <= span.start),
            )
            .filter(|block| block.start <= span.start)
            .cloned();
        if let Some(block) = comment {
            self.close_inline();
            match self.html_block.take() {
                Some(open) if open.start == block.start => {
                    self.html_block = Some(open.start..span.end);
                }
                open => {
                    self.html_block = open;
                    self.flush_html_block();
                    self.html_block = Some(span.clone());
                }
            }
            if span.end >= block.end {
                self.flush_html_block();
            }
            return;
        }
        if let Some(tag) = nested_at(self.source, &segmentation.tags, &span) {
            self.flush_html_block();
            self.close_inline();
            self.emit_spanning(tag, false);
            return;
        }
        self.close_inline();
        match self.html_block.take() {
            // A tokenizer reports an HTML block one line at a time, so
            // the lines are gathered back into one node. Where one block
            // ends and the next begins has to be read off the spans:
            // the lines of a block follow each other, and two blocks are
            // separated by at least the blank line between them. The
            // block wrapper itself carries nothing and is dropped (see
            // `pulldown::container`), so it cannot say instead.
            Some(open) if same_html_block(self.source, &open, &span) => {
                self.html_block = Some(open.start..span.end);
            }
            Some(open) => {
                self.html_block = Some(open);
                self.flush_html_block();
                self.html_block = Some(span);
            }
            None => self.html_block = Some(span),
        }
    }

    /// Turn the gathered HTML block into nodes.
    ///
    /// A comment becomes a `comment` node when comments are enabled, gathered
    /// as [`comment_blocks`] found it. Any other HTML block was
    /// already read again as markdown by [`undo_html`], as markdown-it with
    /// `html: false` reads it: it has no HTML block rule (#98). What still
    /// arrives here otherwise -- in a run with no free sentinel, or past the
    /// pass limit -- is the nearest shape without one: paragraphs of literal
    /// text, one per run of non-blank lines, each line a text node and the
    /// lines joined by soft breaks.
    ///
    /// This used to attach the raw markup as one bare `text` node in the
    /// block position, a shape upstream never produces and one the `document`
    /// schema rejects: every document with an HTML comment and a tag failed
    /// validation with "Can't nest 'text' in 'document'".
    fn flush_html_block(&mut self) {
        let Some(span) = self.html_block.take() else {
            return;
        };
        if let Some(comment) = self.comment_node(&span) {
            self.attach(comment);
            return;
        }
        for lines in paragraph_runs(self.source, &span) {
            if let Some(node) = self.literal_paragraph(&lines) {
                self.attach(node);
            }
        }
    }

    /// A paragraph of literal text, one text node per line, as markdown-it
    /// builds a paragraph from lines it does not parse as anything else.
    /// `None` for no lines, which `paragraph_runs` never yields, and past the
    /// limit of nodes.
    fn literal_paragraph(&mut self, lines: &[Range<usize>]) -> Option<Node<'s>> {
        // The `inline`, a text for each line, and a break between two.
        if !self.count(2 * lines.len()) {
            return None;
        }
        let span = lines.first()?.start..lines.last()?.end;
        let mut paragraph = self.node(NodeType::Paragraph, span);
        let mut inline = Node::new(NodeType::Inline);
        inline.lines.clone_from(&paragraph.lines);
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                let mut breaker = Node::new(NodeType::Softbreak);
                breaker.inline = true;
                inline.push(breaker);
            }
            let content = self.slice(line).to_string();
            let mut text = self.text_node(content, line.clone());
            text.inline = true;
            inline.push(text);
        }
        inline.shrink();
        paragraph.push(inline);
        Some(paragraph)
    }

    /// The `alt` of the image at `span`, whose text ends at `text_end`: the
    /// source of its label, as markdown-it's image rule takes it.
    ///
    /// markdown-it hands the inline rules a paragraph's lines without their
    /// container prefixes, so a line of the label after the first is without
    /// the `>` and whitespace up to the column its run starts at, and keeps
    /// any indentation past it. Line endings are `\n`, as markdown-it
    /// normalises them. The label ends at the first `]` after its text, read in
    /// the masked text, where no tag can hide one.
    fn image_alt(&mut self, span: &Range<usize>, text_end: usize, masked: &str) -> Option<String> {
        let open = span.start + 2;
        if self.source.get(span.start..open) != Some("![") {
            return None;
        }
        let from = text_end.max(open);
        let close = from + masked.get(from..span.end)?.find(']')?;
        let label = self.source.get(open..close)?;
        let label = self.unprefixed(label, open)?;
        // markdown-it's table rule unescapes a cell's `\|` before the image
        // rule reads the label.
        let in_cell = self.in_cell();
        let mut alt = String::with_capacity(label.len());
        let mut characters = label.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '\0' => alt.push('\u{fffd}'),
                '\\' if in_cell && characters.peek() == Some(&'|') => {}
                other => alt.push(other),
            }
        }
        Some(alt)
    }

    /// Whether the node being built is in a table cell, where markdown-it's
    /// table rule has unescaped every `\|` before the inline rules read it.
    fn in_cell(&self) -> bool {
        self.cells > 0
    }

    /// How many columns of container prefix markdown-it strips from each line
    /// of the inline run being built after its first: `at` is where the run
    /// starts when none has.
    fn continuation_column(&mut self, at: usize) -> Option<usize> {
        let run = self.inline_span.as_ref().map_or(at, |run| run.start);
        if let Some((_, column)) = self.run_column.filter(|&(last, _)| last == run) {
            return Some(column);
        }
        let line_start = self
            .source
            .get(..run)
            .and_then(|head| head.rfind(['\n', '\r']))
            .map_or(0, |at| at + 1);
        let column = content_column(self.source.get(line_start..run)?, self.items > 0);
        self.run_column = Some((run, column));
        Some(column)
    }

    /// `text`, a part of the inline run being built, as the inline rules read
    /// it ([`unprefixed`]). Only a text with a line break needs the column.
    fn unprefixed<'t>(&mut self, text: &'t str, at: usize) -> Option<Cow<'t, str>> {
        if !text.contains(LINE_BREAK) {
            return Some(Cow::Borrowed(text));
        }
        let column = self.continuation_column(at)?;
        Some(Cow::Owned(unprefixed(text, column)))
    }

    /// Whether raw HTML at `span` -- inline, or one line of a block -- stays
    /// HTML rather than being read again as markdown: a block tag the
    /// segmenter masked as `<? ... ?>`, which the HTML arms turn back into the
    /// tag, and an inline comment when comments are nodes. A comment block is
    /// [`comment_blocks`]' to find.
    fn keeps_html(&self, span: &Range<usize>, segmentation: &Segmentation) -> bool {
        nested_at(self.source, &segmentation.tags, span).is_some()
            || self.comment_body(span).is_some()
    }

    /// What is between `<!--` and `-->`, when comments are enabled and the
    /// markup at `span` is one comment.
    fn comment_body(&self, span: &Range<usize>) -> Option<&'s str> {
        if !self.options.allow_comments {
            return None;
        }
        comment_body(self.slice(span))
    }

    /// The `comment` node for `span`, when comments are enabled and the
    /// markup is one comment.
    fn comment_node(&mut self, span: &Range<usize>) -> Option<Node<'s>> {
        let inner = self.comment_body(span)?;
        // Upstream reads the source with every line break made `\n`.
        let content = inner.trim().replace("\r\n", "\n").replace('\r', "\n");
        Some(self.comment_with(content, span))
    }

    /// The `comment` node for an inline comment at `span`.
    ///
    /// Upstream's inline rule reads a paragraph's lines without their
    /// container prefixes, so a line after the first is without the `>` and
    /// whitespace up to the column its run starts at, as an image's `alt` is.
    /// A comment block keeps them: its block rule reads the source.
    fn inline_comment(&mut self, span: &Range<usize>) -> Option<Node<'s>> {
        let inner = self.comment_body(span)?;
        let mut content = self.unprefixed(inner, span.start)?.trim().to_string();
        if self.in_cell() {
            content = content.replace("\\|", "|");
        }
        Some(self.comment_with(content, span))
    }

    fn comment_with(&mut self, content: String, span: &Range<usize>) -> Node<'s> {
        let mut node = self.node(NodeType::Comment, span.clone());
        node.set("content", Value::String(content));
        node
    }

    /// Build the text event at `at` as what a row comment ([`row_comment`])
    /// makes of it, and say whether it did: the comment the event opens, or
    /// the part of it past the comment that an earlier event opened, which
    /// `seen` holds the end of. A `\|` in the comment is a text event of its
    /// own, so the comment can run past the event that opens it.
    fn row_text(
        &mut self,
        at: &RowText<'_>,
        seen: &mut RowComments,
        segmentation: &Segmentation,
    ) -> bool {
        let RowText {
            text,
            buffer,
            run,
            span,
        } = *at;
        if span.start < seen.end {
            let rest = text.get(seen.end..span.end).unwrap_or("");
            if !rest.is_empty() {
                let event = Event::Text(Cow::Borrowed(rest));
                let start = run + seen.end;
                self.event(&event, start..start + rest.len(), segmentation);
            }
            return true;
        }
        let Some(end) = row_comment(text, buffer, span, &mut seen.none_before) else {
            return false;
        };
        seen.end = end;
        let comment = run + span.start..run + end;
        let rest = text.get(end.min(span.end)..span.end).unwrap_or("");
        self.row_comment(comment, rest, segmentation);
        true
    }

    /// A comment that opens a table row, at `comment`, and `rest`, the text
    /// after it in the cell's first text event ([`row_comment`]), which is
    /// text as any other.
    fn row_comment(&mut self, comment: Range<usize>, rest: &str, segmentation: &Segmentation) {
        self.open_inline(&comment);
        if let Some(inner) = self.comment_body(&comment) {
            // Upstream's table rule unescapes a cell's `\|` before its inline
            // rules read it.
            let content = inner.trim().replace("\\|", "|");
            let node = self.comment_with(content, &comment);
            self.attach(node);
        }
        if !rest.is_empty() {
            let span = comment.end..comment.end + rest.len();
            self.event(&Event::Text(Cow::Borrowed(rest)), span, segmentation);
        }
    }

    /// Inline HTML that is still HTML: a comment, or the literal text of
    /// something that is not one.
    ///
    /// Upstream runs markdown-it with `html: false`, so raw HTML is text there,
    /// and adds a comment rule when `allowComments` is on. A comment becomes a
    /// `comment` node when comments are enabled. Any other inline HTML was
    /// already read again as text by [`undo_html`], escapes, entities,
    /// tags and all (#89). What still arrives here as text -- in a run with no
    /// free sentinel, or past the pass limit -- carries the markup verbatim.
    fn html_node(&mut self, span: Range<usize>) -> Node<'s> {
        if let Some(comment) = self.inline_comment(&span) {
            return comment;
        }
        let raw = self.slice(&span).to_string();
        self.text_node(raw, span)
    }

    fn start(
        &mut self,
        container: &Container<'_>,
        span: Range<usize>,
        segmentation: &Segmentation,
    ) {
        match container {
            Container::Emphasis
            | Container::Strong
            | Container::Strikethrough
            | Container::Link { .. }
            | Container::Image { .. } => self.open_inline(&span),
            _ => self.close_inline(),
        }

        match container {
            Container::Paragraph => {
                let node = self.node(NodeType::Paragraph, span);
                self.open(node);
            }
            Container::Heading { level } => self.open_heading(*level, span),
            Container::Blockquote => {
                let node = self.node(NodeType::Blockquote, span);
                self.open(node);
            }
            Container::List { ordered, start } => self.open_list(*ordered, *start, span),
            Container::Item => {
                let node = self.node(NodeType::Item, span);
                self.open(node);
            }
            Container::CodeBlock { info } => {
                // The info string is on the opening line.
                let opening = span.start
                    ..self
                        .slice(&span)
                        .find('\n')
                        .map_or(span.end, |offset| span.start + offset);
                let info = info.as_ref().map(|info| {
                    let mut values = [info.to_string()];
                    self.unmask(&mut values, &opening, segmentation);
                    let [info] = values;
                    info
                });
                self.fence = Some(Fence {
                    content_end: span.start,
                    span,
                    info,
                    content: String::new(),
                    content_start: None,
                    places: Places::default(),
                    split: false,
                });
            }
            Container::Emphasis => {
                let marker = marker(self.slice(&span), 1);
                let mut node = self.node(NodeType::Em, span);
                node.set("marker", Value::String(marker));
                self.open(node);
            }
            Container::Strong => {
                let marker = marker(self.slice(&span), 2);
                let mut node = self.node(NodeType::Strong, span);
                node.set("marker", Value::String(marker));
                self.open(node);
            }
            Container::Strikethrough => {
                let node = self.node(NodeType::S, span);
                self.open(node);
            }
            Container::Link { destination, .. } | Container::Image { destination, .. }
                if !safe_destination(destination) =>
            {
                self.refuse_link(&span, segmentation);
            }
            Container::Link { destination, title } => {
                let autolink = self.slice(&span).starts_with('<');
                self.open_link(OpenLink::opened(span.start, autolink));
                let mut node = self.node(NodeType::Link, span);
                node.set("href", Value::String(destination.to_string()));
                if !title.is_empty() {
                    node.set("title", Value::String(title.to_string()));
                }
                self.open(node);
            }
            Container::Image { destination, title } => {
                self.open_link(OpenLink {
                    in_image: true,
                    ..OpenLink::opened(span.start, false)
                });
                let mut node = self.node(NodeType::Image, span);
                node.set("alt", Value::String(String::new()));
                node.set("src", Value::String(destination.to_string()));
                if !title.is_empty() {
                    node.set("title", Value::String(title.to_string()));
                }
                self.open(node);
            }
            Container::Table { .. }
            | Container::TableHead
            | Container::TableRow
            | Container::TableCell => self.start_table(container, span),
        }
    }

    /// The table containers, which need two wrappers markdown-it has and
    /// pulldown-cmark does not.
    ///
    /// markdown-it puts a `tr` inside the `thead` and a `tbody` around the body
    /// rows. pulldown-cmark's `TableHead` *is* the header row, and its body rows
    /// are direct children of the table. Both wrappers are synthesised here, so
    /// a table schema sees the shape upstream documents.
    fn start_table(&mut self, container: &Container<'_>, span: Range<usize>) {
        match container {
            Container::Table { alignments } => {
                self.alignments.clone_from(alignments);
                let node = self.node(NodeType::Table, span);
                self.open(node);
            }
            Container::TableHead => {
                self.in_head = true;
                let node = self.node(NodeType::Thead, span);
                self.open(node);
                let row = self.node(NodeType::Tr, self.span_of_top());
                self.open(row);
                self.column = 0;
            }
            Container::TableRow => {
                if !self.in_body {
                    let body = self.node(NodeType::Tbody, span.clone());
                    self.open(body);
                    self.in_body = true;
                }
                let node = self.node(NodeType::Tr, span);
                self.open(node);
                self.column = 0;
            }
            _ => {
                let node_type = if self.in_head {
                    NodeType::Th
                } else {
                    NodeType::Td
                };
                let align = self
                    .alignments
                    .get(self.column)
                    .copied()
                    .unwrap_or(Alignment::None)
                    .as_str();
                let mut node = self.node(node_type, span);
                if let Some(align) = align {
                    node.set("align", Value::String(align.to_string()));
                }
                self.column += 1;
                self.open(node);
            }
        }
    }

    /// The span of the node on top of the stack, for a synthesised sibling.
    fn span_of_top(&self) -> Range<usize> {
        self.stack
            .last()
            .and_then(|node| node.location.map(|location| location.span()))
            .unwrap_or(0..0)
    }

    fn end(&mut self, kind: ContainerKind, span: Range<usize>, segmentation: &Segmentation) {
        match kind {
            ContainerKind::Emphasis | ContainerKind::Strong | ContainerKind::Strikethrough => {
                let node = self.pop();
                self.attach(node);
                return;
            }
            ContainerKind::Link | ContainerKind::Image
                if self.links.last().is_some_and(|link| link.refused) =>
            {
                // What follows the text -- `](`, the destination and the title
                // -- is text too.
                let text_end = self.close_link().map_or(span.start, |link| link.text_end);
                let closing = text_end.min(span.end)..span.end;
                let text = unescape(self.slice(&closing));
                self.text(&text, closing, &segmentation.tags);
                return;
            }
            ContainerKind::Link => {
                self.restore_destination(&span, segmentation);
                let node = self.pop();
                self.attach(node);
                return;
            }
            ContainerKind::Image => {
                let text_end = self.links.last().map(|link| link.text_end);
                self.restore_destination(&span, segmentation);
                // Upstream treats an image as a leaf: its `alt` is the source
                // of its label (#96), and its children are dropped -- an inline
                // tag its label leaves open with them, which is above it, also
                // when that is a slot.
                if let Some(index) = self
                    .stack
                    .iter()
                    .rposition(|node| node.node_type == NodeType::Image)
                {
                    while self.stack.len() > index + 1 {
                        let node = self.pop();
                        self.attach(node);
                    }
                }
                let mut node = self.pop();
                // The image around this one drops it, so its `alt` is not
                // copied out of the label of every level.
                if !self.in_image() {
                    let alt = text_end
                        .and_then(|text_end| self.image_alt(&span, text_end, &segmentation.masked))
                        .unwrap_or_else(|| collect_text(&node));
                    node.set("alt", Value::String(alt));
                }
                node.children.clear();
                node.slots.clear();
                self.attach(node);
                return;
            }
            _ => self.close_inline(),
        }

        match kind {
            ContainerKind::Heading => self.close_heading(),
            ContainerKind::TableHead => {
                // Close the synthesised `tr` as well as the `thead`.
                self.in_head = false;
                let row = self.pop();
                self.attach(row);
                let node = self.pop();
                self.attach(node);
            }
            ContainerKind::Table => {
                if self.in_body {
                    self.in_body = false;
                    let body = self.pop();
                    self.attach(body);
                }
                let node = self.pop();
                self.attach(node);
            }
            // The tokenizer's paragraph was closed where a tag split it.
            ContainerKind::Paragraph if self.resumed => self.resumed = false,
            _ => {
                self.close_block_tags();
                let node = self.pop();
                // A container the tokenizer opened inside a tag's span held only
                // the tag's masked body, which was dropped.
                if node.children.is_empty() && span.start < self.skip_to {
                    return;
                }
                self.attach(node);
            }
        }
    }

    /// Whether nothing but indentation and quote markers precede a tag on its
    /// line.
    ///
    /// A `>` the tokenizer read as text rather than as a marker, past four
    /// columns of indentation or on a lazy line, is a text node before the tag.
    fn begins_line(&self, tag: &TagSpan) -> bool {
        if self.inline_parent.is_some()
            && self
                .stack
                .last()
                .and_then(|top| top.children.last())
                .is_some_and(|child| {
                    !matches!(child.node_type, NodeType::Softbreak | NodeType::Hardbreak)
                })
        {
            return false;
        }
        let head = self.source.get(..tag.outer.start).unwrap_or("");
        let line = head
            .rfind('\n')
            .map_or(head, |newline| head.get(newline + 1..).unwrap_or(""));
        line.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'>'))
    }

    /// Whether the open inline run belongs to a paragraph the parser can split,
    /// or to a tight list item, which has no paragraph to split.
    ///
    /// A heading's run cannot be split. Nor can a run with an emphasis or a
    /// link open across the tag's line, whose end the tokenizer has already
    /// matched past it.
    fn splittable(&self) -> bool {
        let Some(owner) = self.inline_parent.and_then(|index| self.stack.get(index)) else {
            return true;
        };
        if self
            .stack
            .last()
            .is_none_or(|top| top.node_type != NodeType::Inline)
        {
            return false;
        }
        matches!(owner.node_type, NodeType::Paragraph | NodeType::Item)
    }

    /// Split the open paragraph at a tag alone on one of its continuation
    /// lines.
    ///
    /// The tokenizer reads a line indented four columns past a paragraph as
    /// part of it, and so does stock markdown-it. Upstream's corpus runs with
    /// `allowIndentation` on (`DIVERGENCES.md` entry 8), which lets the tag
    /// interrupt the paragraph there, and the segmenter this replaced always
    /// split at such a line. So the paragraph ends before the tag, and what
    /// follows the tag is a paragraph of its own.
    fn split_paragraph(&mut self, tag: &TagSpan) {
        // The break before the tag's line ends the paragraph instead. No hard
        // break ends a paragraph: two spaces go with it, and a backslash is
        // text, as at the end of any paragraph.
        let top = self.top();
        let hard = top.node_type == NodeType::Inline
            && top
                .children
                .pop_if(|child| {
                    matches!(child.node_type, NodeType::Softbreak | NodeType::Hardbreak)
                })
                .is_some_and(|child| child.node_type == NodeType::Hardbreak);
        let head = self.slice(&(0..tag.outer.start));
        let previous = head.get(..head.rfind('\n').unwrap_or(0)).unwrap_or("");
        let previous = previous.strip_suffix('\r').unwrap_or(previous);
        if hard && previous.ends_with('\\') {
            let slash = previous.len() - 1;
            let node = self.text_node("\\".to_string(), slash..previous.len());
            self.attach(node);
        }
        self.close_inline();
        // In a tight list item there is no paragraph to close, and no paragraph
        // end will come to resume from.
        if !self.resumed && self.top().node_type == NodeType::Paragraph {
            let node = self.pop();
            self.attach(node);
            self.resumed = true;
        }
        self.emit_spanning(tag, false);
    }

    /// Whether an event carries nothing but the body of a tag already emitted.
    ///
    /// An HTML block line runs on past the tag to its newline, so only what
    /// follows the tag decides. Containers never qualify: dropping one would
    /// unbalance the stack.
    fn inside_emitted_tag(&self, event: &Event<'_>, span: &Range<usize>) -> bool {
        span.start < self.skip_to
            && !matches!(event, Event::Start(_) | Event::End(_))
            && self
                .source
                .get(self.skip_to.min(span.end)..span.end)
                .is_none_or(|rest| rest.trim().is_empty())
    }

    /// Whether a break follows the last tag emitted, with nothing but spaces
    /// between them: the tag ends its line, and the break ends that.
    fn ends_tag_line(&self, span: &Range<usize>) -> bool {
        self.skip_to > 0
            && self
                .source
                .get(self.skip_to..span.start)
                .is_some_and(|gap| gap.bytes().all(|byte| matches!(byte, b' ' | b'\t')))
    }

    /// Close every block tag still open inside the container that is closing.
    ///
    /// Upstream's parser closes only the node on top of its stack, so there the
    /// container's closing token becomes a `missing-opening` error, the
    /// container stays open, and the rest of the document lands inside the tag.
    /// Here the tag closes with its container and reports `missing-closing`, as
    /// an inline tag left open at the end of its paragraph does.
    fn close_block_tags(&mut self) {
        while self.stack.len() > 1 && self.top().node_type == NodeType::Tag {
            let mut node = self.pop();
            let name = node.name().to_string();
            node.errors.push(ValidationError::missing_closing(&name));
            self.attach(node);
        }
    }

    // ---- headings --------------------------------------------------------

    /// Open a heading. Every heading that reaches here is an ATX heading:
    /// [`undo_setext`] has already undone the setext ones.
    fn open_heading(&mut self, level: u8, span: Range<usize>) {
        let mut node = self.node(NodeType::Heading, span);
        node.set("level", Value::Number(f64::from(level)));
        self.open(node);
    }

    fn close_heading(&mut self) {
        let node = self.pop();
        self.attach(node);
    }

    // ---- lists -----------------------------------------------------------

    fn open_list(&mut self, ordered: bool, start: Option<u64>, span: Range<usize>) {
        let marker = list_marker(self.slice(&span), ordered);
        let mut node = self.node(NodeType::List, span);
        node.set("ordered", Value::Boolean(ordered));
        // Upstream reports `start` only when markdown-it does, and markdown-it
        // omits the attribute for a list beginning at 1. `parser.test.ts` asserts
        // exactly that.
        if let Some(start) = start.filter(|&start| ordered && start != 1) {
            #[allow(
                clippy::cast_precision_loss,
                reason = "the grammar's one numeric type is f64; a list ordinal \
                          large enough to lose precision is not a document"
            )]
            node.set("start", Value::Number(start as f64));
        }
        node.set("marker", Value::String(marker));
        self.open(node);
    }

    // ---- fences ----------------------------------------------------------

    /// Add one line of a code block's content.
    ///
    /// The tokenizer's text is used, as everywhere, unless a tag overlaps the
    /// line. Then the line is read from the source: the tokenizer saw the tag
    /// masked, and a code block's content is literal.
    fn code_text(&mut self, text: &str, span: Range<usize>, tags: &[TagSpan]) {
        let indented = self
            .fence
            .as_ref()
            .is_some_and(|fence| fence.info.is_none());
        if indented && let Some(tag) = nested_at(self.source, tags, &span) {
            self.split_code(tag);
            return;
        }
        let piece = if overlaps(tags, &span) {
            self.slice(&span)
        } else {
            text
        };
        let Some(fence) = &mut self.fence else {
            return;
        };
        let blank = piece.trim().is_empty();
        // A part split off after a tag starts at its first line with content, as
        // any indented code block does.
        if fence.split && fence.content.is_empty() && blank {
            return;
        }
        if fence.content_start.is_none() {
            fence.content_start = Some(span.start);
            if fence.split {
                fence.span.start = span.start;
            }
        }
        fence.places.push(piece.len(), span.clone());
        fence.content.push_str(piece);
        if !blank {
            fence.content_end = span.end;
        }
    }

    /// Split an indented code block at a tag alone on one of its lines.
    ///
    /// Upstream has no indented code block -- it disables markdown-it's `code`
    /// rule -- so a tag alone on its line is a block tag at any indentation.
    /// pulldown-cmark reads four columns in as code (`DIVERGENCES.md` entry 11).
    /// The lines around the tag stay code, and the tag is a tag.
    fn split_code(&mut self, tag: &TagSpan) {
        let Some(mut before) = self.fence.take() else {
            return;
        };
        let end = before.span.end;
        trim_blank_lines(&mut before.content);
        if !before.content.is_empty() {
            before.span.end = before.content_end;
            self.fence = Some(before);
            self.close_fence();
        }
        self.emit_spanning(tag, false);
        self.fence = Some(Fence {
            span: tag.outer.end..end,
            info: None,
            content: String::new(),
            content_start: None,
            content_end: tag.outer.end,
            places: Places::default(),
            split: true,
        });
    }

    /// Build the code-block node now that its content is known.
    fn close_fence(&mut self) {
        let Some(mut fence) = self.fence.take() else {
            return;
        };
        if fence.split {
            trim_blank_lines(&mut fence.content);
            fence.span.end = fence.content_end;
        }
        // An indented code block is never empty as the tokenizer reports it. One
        // that is empty here held nothing but the masked body of a tag, or
        // nothing after a tag that split it.
        if fence.info.is_none() && fence.content.is_empty() {
            return;
        }
        let mut node = self.node(NodeType::Fence, fence.span.clone());
        node.set("content", Value::String(fence.content.clone()));

        let info = fence.info.unwrap_or_default();
        if let Some(language) = info.split(' ').next()
            && !language.is_empty()
            && language != OPEN
        {
            node.set("language", Value::String(language.to_string()));
        }

        // The info string may carry an annotation: ```` ```js {% #id %} ````.
        // Upstream parses it in a core pass over the token stream; here it is
        // read straight off the fence line, which is the same information.
        if let Some(start) = info.find(OPEN)
            && let Some(end) = find_tag_end(&info, start)
        {
            let body = info.get(start + OPEN.len()..end).unwrap_or("").trim();
            // The spans are dropped here, and the node keeps no attribute
            // locations. `info` is the tokenizer's reconstruction of the info
            // string rather than a slice of the document, so there is no base
            // offset to translate them against and no honest position to report.
            match parse_tag_spanned(body) {
                Ok((
                    TagItem::Annotation { attributes } | TagItem::TagOpen { attributes, .. },
                    _,
                )) => {
                    annotate(&mut node, &attributes);
                }
                Ok(_) => {}
                Err(error) => node.errors.push(ValidationError::new(
                    "fence-tag-error",
                    crate::ast::ErrorLevel::Error,
                    format!("Syntax error in fence tag: {}", error.message()),
                )),
            }
        }

        let process = matches!(node.get("process"), Some(Value::Boolean(true)));
        if !process {
            self.attach(node);
            return;
        }

        // `DIVERGENCES.md` entry 1: this is the opt-in path, not the default.
        self.open(node);
        self.fence_children(&fence.content, &fence.places);
        // `DIVERGENCES.md` entry 13: a tag left open closes with the fence.
        self.close_block_tags();
        let node = self.pop();
        self.attach(node);
    }

    /// Upstream's `parseTags`: split fence content into text and tags.
    ///
    /// The one subtlety is upstream's whitespace rule. A tag that is alone on
    /// its line absorbs the newline before it, so `foo\n{% x /%}\nbar` yields
    /// `"foo\n"`, the tag, `"\nbar"` rather than an empty line either side.
    fn fence_children(&mut self, content: &str, places: &Places) {
        let mut ends = TagEnds::new(content);
        let mut cursor = 0;
        let mut pos = 0;
        // The last newline before `pos`, looked for up to `searched`, and the
        // first one after the last tag. Each part of a line is read once,
        // however many tags the line has.
        let (mut newline, mut searched, mut line_end) = (None, 0, 0);
        while pos < content.len() {
            if content
                .get(pos..)
                .is_none_or(|rest| !rest.starts_with(OPEN))
            {
                pos += 1;
                continue;
            }
            let Some(end) = ends.find(pos) else {
                pos += OPEN.len();
                continue;
            };
            let outer = pos..end + CLOSE.len();
            let find = |range: Range<usize>| content.get(range).unwrap_or("");
            newline = find(searched..pos)
                .rfind('\n')
                .map(|offset| searched + offset)
                .or(newline);
            searched = pos;
            if line_end < end {
                line_end = find(end..content.len())
                    .find('\n')
                    .map_or(content.len(), |offset| end + offset);
            }
            let preceding_end = match newline {
                Some(line_start)
                    if find(line_start..pos).trim_end().is_empty()
                        && find(outer.end..line_end).trim_start().is_empty() =>
                {
                    line_start
                }
                _ => pos,
            };
            self.push_fence_text(content, cursor..preceding_end, places);
            let document_span = places.span(&outer);
            let pair = self.line_pair(&document_span);
            let quote_markers = places
                .gaps(&outer)
                .flat_map(|gap| {
                    let bytes = self.slice(&gap).bytes();
                    gap.zip(bytes)
                        .filter_map(|(at, byte)| (byte == b'>').then_some(at))
                })
                .collect();
            let span = TagSpan {
                inner: document_span.start + OPEN.len()
                    ..document_span.end.saturating_sub(CLOSE.len()),
                outer: document_span,
                lines: [
                    pair.first().copied().unwrap_or(0),
                    pair.get(1).copied().unwrap_or(0),
                ],
                quote_markers,
                nested: false,
            };
            self.tag(&span, false);
            cursor = outer.end;
            pos = outer.end;
        }
        self.push_fence_text(content, cursor..content.len(), places);
    }

    fn push_fence_text(&mut self, content: &str, range: Range<usize>, places: &Places) {
        let Some(text) = content.get(range.clone()) else {
            return;
        };
        if text.is_empty() {
            // Upstream emits the empty text token and `handleToken` drops it.
            return;
        }
        let node = self.text_node(text.to_string(), places.span(&range));
        self.attach(node);
    }

    // ---- text ------------------------------------------------------------

    /// Emit a text run, splitting it around any inline tags it contains.
    ///
    /// With no tag in it the tokenizer's own string is used, so backslash
    /// escapes and character entities are already resolved. With any part of a
    /// tag in it the pieces come from the original source instead -- the
    /// tokenizer only ever saw filler there -- and carry a backslash unescape of
    /// their own. Entity references inside such a run are left as written, which
    /// is the one place the two paths differ and is why the fast path is the
    /// default rather than an optimisation.
    ///
    /// A tag that spans lines reaches here in pieces, one per line. It is
    /// emitted from the run it starts in, and the pieces after it are dropped.
    fn text(&mut self, text: &str, span: Range<usize>, tags: &[TagSpan]) {
        // A run that starts inside a tag already emitted carries the tag's
        // masked tail first; only what follows the tag is text.
        let tail = span.start < self.skip_to;
        let span = if tail { self.skip_to..span.end } else { span };
        self.open_inline(&span);
        // An autolink's text is its source, tags and all: markdown-it reads
        // `<https://a.b/{%$x%}>` as an autolink before Markdoc looks for tags.
        if self.links.last().is_some_and(|link| link.autolink) {
            let node = self.text_node(self.slice(&span).to_owned(), span);
            self.attach(node);
            return;
        }
        if !tail && !overlaps(tags, &span) {
            if !text.is_empty() {
                let node = self.text_node(text.to_string(), span);
                self.attach(node);
            }
            return;
        }

        let limit = self.ends.last().copied().unwrap_or(self.source.len());
        let first = tags.partition_point(|tag| tag.outer.end <= span.start);
        let mut cursor = span.start;
        for tag in tags
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|tag| tag.outer.start < span.end)
        {
            // A tag that began before this run, or that runs past the end of the
            // block, was never one: its text is literal.
            if tag.outer.start < span.start || tag.outer.end > limit {
                continue;
            }
            self.push_source_text(cursor..tag.outer.start);
            if tag.outer.end > span.end {
                self.emit_spanning(tag, true);
                return;
            }
            self.tag(tag, true);
            cursor = tag.outer.end;
        }
        self.push_source_text(cursor..span.end);
    }

    fn push_source_text(&mut self, span: Range<usize>) {
        let text = unescape(self.slice(&span));
        if text.is_empty() {
            return;
        }
        let node = self.text_node(text, span);
        self.attach(node);
    }
}

/// The delimiter a span opens with, up to `len` bytes.
///
/// `*a*` opens with `*`, `**a**` with `**`. markdown-it reports this as
/// `token.markup`; here it is the head of the container's span, which is why
/// container ranges have to cover their delimiters.
fn marker(span: &str, len: usize) -> String {
    span.chars().take(len).collect()
}

/// The bullet or delimiter a list is written with.
///
/// markdown-it's `token.markup` is the bullet for an unordered list and the `.`
/// or `)` for an ordered one.
fn list_marker(span: &str, ordered: bool) -> String {
    let trimmed = span.trim_start();
    if !ordered {
        return trimmed.chars().next().map(String::from).unwrap_or_default();
    }
    trimmed
        .chars()
        .find(|character| *character == '.' || *character == ')')
        .map_or_else(|| ".".to_string(), String::from)
}

/// The bytes that the parse of a source of `len` bytes may tokenize again, in
/// all its runs together.
///
/// A run is tokenized again while a reading turns a setext heading or raw HTML
/// into text, which can uncover the next one. Without a limit, 50 KB of `-`
/// lines, each uncovered by the one before, take most of a minute. The limit
/// is in bytes, so that a small document can take hundreds of readings: fences
/// with an HTML line right before them need one each. A large document gets
/// thirty of its own length, so the time stays linear in it.
///
/// Past the budget, the headings and the raw HTML that are left keep the
/// tokenizer's reading: a heading node, and the literal text of
/// [`Builder::flush_html_block`]. A fence that such HTML hides then opens where
/// the next one closes, so what follows can swap code and text. The document
/// says so with a `reading-budget-exceeded` error for each such run.
pub(crate) fn reread_budget(len: usize) -> usize {
    len.saturating_mul(30).max(10_000_000)
}

/// What ends a line: `\n`, `\r\n`, or a bare `\r`, as CommonMark has it.
const LINE_BREAK: [char; 2] = ['\n', '\r'];

/// What [`undo_setext`] writes over the first byte of an underline that must
/// stay text, paired with the marker it stands for (`=`, then `-`), and what
/// [`undo_html`] writes over a `<` of raw HTML. Each occurs nowhere
/// else in the run, written or as a character reference, so finding one in a
/// string means its marker; [`None`] where no such character is left.
#[derive(Clone, Copy)]
struct Sentinels {
    underline: Option<[(char, char); 2]>,
    html: Option<char>,
}

/// The ASCII punctuation [`undo_html`] prefers for a `<`, in order.
///
/// Punctuation, as `<` is, or a `*` or `_` beside it would flank differently.
/// These are the ones that no inline rule, table or strikethrough reads, at
/// the start of a line or beside anything markup can hold, and that cannot
/// make markup again with what follows a `<`: not `/`, which turns `<<b>`
/// into `</b>`, and not `?`.
const HTML_SENTINELS: [char; 7] = ['^', '$', '@', '\'', '"', ',', ':'];

impl Sentinels {
    /// The sentinels for `text`.
    ///
    /// An underline's are control characters: CommonMark gives one no
    /// meaning, so a line that starts with one still continues the paragraph.
    /// So is a `<`'s when prose holds every punctuation candidate, which it
    /// readily does: a `*` beside the markup may then flank differently, and
    /// a link destination written inside the markup with a `<` in it is no
    /// destination, as a control character ends one, but no string comes
    /// back wrong. A run that holds every control character keeps what has no
    /// sentinel, which no document does.
    fn for_run(text: &str) -> Sentinels {
        let decoded = referenced(text);
        let absent = |candidate: &char| !text.contains(*candidate) && !decoded.contains(candidate);
        let mut free = ('\u{1}'..='\u{8}').chain('\u{e}'..='\u{1f}').filter(absent);
        let underline = free.next().zip(free.next());
        let html = HTML_SENTINELS
            .into_iter()
            .find(absent)
            .or_else(|| free.next());
        Sentinels {
            underline: underline.map(|(equals, dash)| [(equals, '='), (dash, '-')]),
            html,
        }
    }

    /// Every sentinel, with the marker it stands for.
    fn pairs(self) -> impl Iterator<Item = (char, char)> {
        self.underline
            .into_iter()
            .flatten()
            .chain(self.html.map(|sentinel| (sentinel, '<')))
    }
}

/// The characters that a character reference in `text` decodes to, among
/// the ones a sentinel can be: any numeric reference, and the named ones for
/// a punctuation candidate. One pass: a reference is at most 32 bytes.
fn referenced(text: &str) -> Vec<char> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices('&') {
        let window = text.get(at + 1..).unwrap_or_default();
        let window = window.get(..window.len().min(33)).unwrap_or(window);
        if let Some((name, _)) = window.split_once(';')
            && let Some(character) = reference_value(name)
            && !found.contains(&character)
        {
            found.push(character);
        }
    }
    found
}

/// What the character reference `&name;` decodes to: any numeric one, and
/// the named ones that decode to a sentinel candidate.
fn reference_value(name: &str) -> Option<char> {
    let number = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        u32::from_str_radix(hex, 16)
            .ok()
            .filter(|_| (1..=6).contains(&hex.len()))?
    } else if let Some(decimal) = name.strip_prefix('#') {
        decimal
            .parse()
            .ok()
            .filter(|_| (1..=7).contains(&decimal.len()))?
    } else {
        return match name {
            "Hat" => Some('^'),
            "dollar" => Some('$'),
            "commat" => Some('@'),
            "apos" => Some('\''),
            "quot" | "QUOT" => Some('"'),
            "comma" => Some(','),
            "colon" => Some(':'),
            _ => None,
        };
    };
    char::from_u32(number)
}

/// Rewrite the underline of every setext heading in `events` so that it
/// cannot be one. Returns the rewritten buffer, or [`None`] when there is no
/// setext heading.
///
/// An ATX heading is always one line and a setext heading never is, so a line
/// break inside the span tells them apart. Whether the span starts with `#`
/// does not: `#a` is not an ATX opening, so `#a` over `---` is setext (#81).
///
/// The underline is the run of `=` or `-` that ends the span. The rewrite
/// keeps every offset. A run of three or more `-` becomes `*`, a thematic
/// break that is never an underline, which is how upstream reads it. Any other
/// run starts with its marker's sentinel instead, which leaves a line of text
/// that continues the paragraph; [`Rewrite::restore`] puts the marker back.
fn undo_setext(buffer: &str, events: &[Spanned<'_>], sentinels: Sentinels) -> Option<String> {
    let mut out: Option<String> = None;
    for (event, span) in events {
        if !matches!(event, Event::Start(Container::Heading { .. })) {
            continue;
        }
        let Some(text) = buffer.get(span.clone()).map(str::trim_end) else {
            continue;
        };
        if !text.contains(LINE_BREAK) {
            continue;
        }
        let Some((sentinel, marker)) = text
            .chars()
            .last()
            .filter(|last| matches!(last, '=' | '-'))
            .and_then(|last| {
                sentinels
                    .underline?
                    .into_iter()
                    .find(|&(_, marker)| marker == last)
            })
        else {
            continue;
        };
        let run = text.len() - text.trim_end_matches(marker).len();
        let start = span.start + text.len() - run;
        let replacement = if marker == '-' && run >= 3 {
            "*".repeat(run)
        } else {
            format!("{sentinel}{}", marker.to_string().repeat(run - 1))
        };
        out.get_or_insert_with(|| buffer.to_string())
            .replace_range(start..start + run, &replacement);
    }
    out
}

/// Whether the HTML block line at `next` continues the block gathered at
/// `open`, which `source` holds: the lines of one block follow each other
/// with at most a container prefix between them -- a `> ` or an item's
/// indent -- and two blocks have at least a blank line between them.
fn same_html_block(source: &str, open: &Range<usize>, next: &Range<usize>) -> bool {
    source
        .get(open.end..next.start)
        .is_some_and(|gap| gap.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'>')))
}

/// The column the content of `prefix`'s containers starts at, `prefix`
/// being a line from its start to where its inline run starts.
///
/// What markdown-it strips from each later line of the run: after a `>`, one
/// space and no tab, which it consumes only in part; after a list marker,
/// every space that follows it, as that is the item's content indent. Bare
/// indentation is the paragraph's own, which later lines keep, but inside an
/// item, where it is the item's content indent on a line after its first.
fn content_column(prefix: &str, in_item: bool) -> usize {
    let containers = prefix.trim_end_matches([' ', '\t']);
    match containers.bytes().last() {
        None if in_item => width(prefix),
        None => 0,
        Some(b'>') => {
            width(containers) + usize::from(prefix.as_bytes().get(containers.len()) == Some(&b' '))
        }
        Some(_) => width(prefix),
    }
}

/// How many columns `text` spans from a line's start, a tab reaching the next
/// multiple of four.
fn width(text: &str) -> usize {
    text.chars().fold(0, |at, character| {
        if character == '\t' {
            (at / 4 + 1) * 4
        } else {
            at + 1
        }
    })
}

/// `text` with every line break made `\n` and, on each line after the first,
/// up to `column` columns of container prefix -- `>`, spaces and tabs --
/// removed, as markdown-it hands a paragraph's lines to its inline rules.
///
/// A tab is as wide as to the next multiple of four, and one that runs past
/// `column` leaves the columns past it as spaces -- but for one right after a
/// `>`, which is kept whole: markdown-it's blockquote rule starts the line at
/// that tab, and only a prefix that goes on past it takes it in.
fn unprefixed(text: &str, column: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if !matches!(character, '\r' | '\n') {
            out.push(character);
            continue;
        }
        if character == '\r' {
            characters.next_if_eq(&'\n');
        }
        out.push('\n');
        let mut at = 0;
        let mut after_marker = false;
        while at < column {
            match characters.peek() {
                Some('>' | ' ') => at += 1,
                Some('\t') => {
                    let next = (at / 4 + 1) * 4;
                    if next > column {
                        if after_marker {
                            break;
                        }
                        out.extend(std::iter::repeat_n(' ', next - column));
                    }
                    at = next;
                }
                _ => break,
            }
            after_marker = characters.next() == Some('>');
        }
    }
    out
}

/// What is between a comment's `<!--` and its first `-->`, when `text` opens
/// with one past its indentation and one follows.
///
/// Upstream's rules, block and inline: the `-->` is looked for from the `<!--`
/// itself, so `<!-->` is an empty comment, and what follows it is not the
/// comment's.
fn comment_body(text: &str) -> Option<&str> {
    let text = text.trim_start();
    if !text.starts_with("<!--") {
        return None;
    }
    let close = text.find("-->")?;
    Some(text.get(4..close).unwrap_or_default())
}

/// Where each comment block in `comments` that lies in the run at `run`
/// opens, when `events`, the run's tokens, do not hold it in one HTML block
/// line.
///
/// The segmenter put each on one line (`CommentLines`), and the tokenizer
/// reads that line as an HTML block wherever a block may start -- and as
/// code in a fenced or indented code block, which the segmenter cannot see
/// from inside a container.
fn misplaced_comments(
    comments: &[Range<usize>],
    run: &Range<usize>,
    events: &[Spanned<'_>],
) -> Vec<usize> {
    let first = comments.partition_point(|comment| comment.start < run.start);
    let mut html = events
        .iter()
        .filter(|(event, _)| matches!(event, Event::Html(_)))
        .map(|(_, span)| run.start + span.start..run.start + span.end)
        .peekable();
    let mut out = Vec::new();
    for comment in comments
        .iter()
        .skip(first)
        .take_while(|comment| comment.end <= run.end)
    {
        while html.next_if(|span| span.end < comment.end).is_some() {}
        if !html
            .peek()
            .is_some_and(|span| span.start <= comment.start && comment.end <= span.end)
        {
            out.push(comment.start);
        }
    }
    out
}

/// The comment blocks among the HTML block lines of `events`, as upstream's
/// block comment rule finds them when comments are nodes, as spans of
/// `buffer`.
///
/// A comment starts at a line opening with `<!--` -- inside another HTML
/// block or a container too -- that some `-->` follows, and ends at the end
/// of the line that holds the first one. What follows it there is dropped,
/// as upstream drops it. A `<!--` that nothing closes is no comment, and its
/// lines are markdown.
///
/// One forward scan: lines inside a comment are passed over, and once no
/// `-->` follows a `<!--`, none follows a later one either.
fn comment_blocks(buffer: &str, events: &[Spanned<'_>]) -> Vec<Range<usize>> {
    let mut blocks: Vec<Range<usize>> = Vec::new();
    let mut closes = true;
    for (event, span) in events {
        if !matches!(event, Event::Html(_)) {
            continue;
        }
        if let Some(last) = blocks.last_mut()
            && span.start < last.end
        {
            last.end = last.end.max(span.end);
            continue;
        }
        let Some(line) = buffer.get(span.clone()) else {
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        if !closes || !line.trim_start().starts_with("<!--") {
            continue;
        }
        let opener = span.start + indent;
        let Some(close) = buffer.get(opener..).and_then(|rest| rest.find("-->")) else {
            closes = false;
            continue;
        };
        let close = opener + close + 3;
        let end = buffer
            .get(close..)
            .and_then(|rest| rest.find('\n'))
            .map_or(buffer.len(), |offset| close + offset + 1);
        blocks.push(span.start..end.max(span.end));
    }
    blocks
}

/// The spans of raw HTML in `events`, in order, as the ones to keep as HTML
/// and the ones to read as markdown. `buffer` holds them.
///
/// Inline HTML is one span per event, kept if `keeps` says so. An HTML block
/// arrives a line at a time. When comments are nodes, its comment blocks are
/// kept whole, as [`comment_blocks`] finds them -- the builder gathers the
/// same ones. Any other line is kept only if `keeps` names it, a masked block
/// tag, and is otherwise read as markdown.
fn html_spans<S, M>(
    buffer: &str,
    events: &[Spanned<'_>],
    keeps: &Keeps<S, M>,
) -> (Vec<Range<usize>>, Vec<Range<usize>>)
where
    S: Fn(&Range<usize>) -> bool,
    M: Fn(usize) -> bool,
{
    let comments = if keeps.comments {
        comment_blocks(buffer, events)
    } else {
        Vec::new()
    };
    let in_comment = |at: usize| {
        comments
            .get(comments.partition_point(|block| block.end <= at))
            .is_some_and(|block| block.start <= at)
    };
    let (mut kept, mut undone) = (Vec::new(), Vec::new());
    let mut blocks = comments.iter().peekable();
    for (event, span) in events {
        let html = matches!(event, Event::Html(_));
        if !html && !matches!(event, Event::InlineHtml(_)) {
            continue;
        }
        while let Some(block) = blocks.next_if(|block| block.start <= span.start) {
            kept.push(block.clone());
        }
        if html && in_comment(span.start) {
            continue;
        }
        if (keeps.span)(span) {
            kept.push(span.clone());
        } else {
            undone.push(span.clone());
        }
    }
    kept.extend(blocks.cloned());
    (kept, undone)
}

/// What [`undo_html`] rewrites where an HTML block opens on the line right
/// after a table: its first `<`, whatever the block is.
///
/// markdown-it with `html: false` has no HTML block to end a table with, and
/// its comment rule does not end one either, so the line is a row -- comment
/// or not, it is the cell's text. CommonMark lets an HTML block interrupt the
/// table. A block tag masked as one stays.
///
/// When comments are nodes and one closes on that line, so does every ASCII
/// punctuation character in it but a `|`: the tokenizer then reads it as one
/// run of text, which [`row_comment`] finds, where upstream's inline rule
/// takes it before any markup inside. A `|` still splits the cell, as the
/// table rule splits the row before the inline rules run.
fn rows_after_tables<M>(
    buffer: &str,
    events: &[Spanned<'_>],
    mask: &M,
    comments: bool,
) -> Vec<usize>
where
    M: Fn(usize) -> bool,
{
    let mut out = Vec::new();
    for pair in events.windows(2) {
        let [
            (Event::End(ContainerKind::Table), table),
            (Event::Html(_), html),
        ] = pair
        else {
            continue;
        };
        let gap = buffer.get(table.end..html.start).unwrap_or("");
        let Some(line) = buffer.get(html.clone()) else {
            continue;
        };
        let Some(open) = line.find('<') else {
            continue;
        };
        let at = html.start + open;
        if gap.contains(LINE_BREAK) || mask(at) {
            continue;
        }
        out.push(at);
        let line = line.get(open..).unwrap_or("");
        let line = line.split(LINE_BREAK).next().unwrap_or("");
        if let Some(close) = line
            .find("-->")
            .filter(|_| comments && line.starts_with("<!--"))
        {
            let comment = line.get(..close + 3).unwrap_or("");
            let bytes = comment.as_bytes();
            out.extend(bytes.iter().enumerate().filter_map(|(offset, &byte)| {
                // A `\` before a `|` keeps it from splitting the cell.
                let escapes_pipe = byte == b'\\' && bytes.get(offset + 1) == Some(&b'|');
                (byte.is_ascii_punctuation() && byte != b'|' && !escapes_pipe)
                    .then_some(at + offset)
            }));
        }
    }
    out
}

/// A text event of a run that [`undo_html`] rewrote, for [`Builder::row_text`]:
/// the run's `text` and the rewritten `buffer`, the offset of the run in the
/// source, and the event's `span` in the run.
#[derive(Clone, Copy)]
struct RowText<'a> {
    text: &'a str,
    buffer: &'a str,
    run: usize,
    span: &'a Range<usize>,
}

/// What [`Builder::row_text`] knows of the row comments of a run so far.
#[derive(Default)]
struct RowComments {
    /// Where the last one ends.
    end: usize,
    /// No `<!--` before this offset opens one, so that many `<!--` in one row
    /// don't each search it.
    none_before: usize,
}

/// Where the comment that the text at `span` opens with ends, when that
/// comment's `<` was rewritten in `buffer` to make the line a table row
/// ([`rows_after_tables`]): `text` holds the comment there, the cell's text,
/// where upstream's inline rule finds it as anywhere else.
///
/// The comment ends in the cell, so no `|` but a `\|` is before its `-->`.
/// The tokenizer reads a `\|` as a text event of its own, so the comment can
/// run past the text at `span`.
///
/// `none_before` is [`RowComments::none_before`]: a cell or a row that ends
/// before a `-->` ends there for each `<!--` in it.
fn row_comment(
    text: &str,
    buffer: &str,
    span: &Range<usize>,
    none_before: &mut usize,
) -> Option<usize> {
    let original = text.get(span.start..)?;
    if span.start < *none_before
        || !original.starts_with("<!--")
        || buffer.get(span.start..=span.start) == Some("<")
    {
        return None;
    }
    let line = original.split(LINE_BREAK).next().unwrap_or_default();
    let close = line.find("-->");
    let bytes = line.as_bytes();
    let cell_end = (1..close.unwrap_or(0))
        .find(|&at| bytes.get(at) == Some(&b'|') && bytes.get(at - 1) != Some(&b'\\'));
    if let (Some(close), None) = (close, cell_end) {
        return Some(span.start + close + 3);
    }
    *none_before = span.start + cell_end.unwrap_or(line.len());
    None
}

/// What stays HTML when [`undo_html`] reads raw HTML as markdown.
struct Keeps<S, M> {
    /// Whether raw HTML at a span stays HTML: an inline span, or one line of
    /// a block.
    span: S,
    /// Whether a block tag masked as `<? ... ?>` starts at an offset.
    mask: M,
    /// Whether comments are nodes, so that a whole comment stays HTML
    /// wherever it is.
    comments: bool,
}

/// Overwrite every `<` of raw HTML in `events` with its sentinel, but what
/// `keeps` says stays HTML. `setext` is the buffer [`undo_setext`] rewrote,
/// if it did, and is edited in place. Returns the rewritten buffer, or
/// [`None`] when nothing was rewritten.
///
/// The sentinel means nothing to CommonMark, so the markup is then read as
/// the text around it, escapes, entities, line breaks and emphasis included,
/// which is what markdown-it with `html: false` makes of it.
///
/// - **Every `<` in the markup, in one pass**, so that markup nested in markup
///   -- `<!-- <!-- -->` -- takes one more tokenization, not one per level. A
///   `<` that opens a masked block tag stays, and so does a whole comment when
///   comments are nodes: upstream finds one anywhere inline.
/// - **A reference link's label is rewritten on both sides.** The tokenizer
///   matches a label to its definition by its text, so `[<b>]` and
///   `[<b>]: /u` have every `<` in the link and in the definition's label
///   rewritten, or neither. Past the budget of the nested labels, the `<` in
///   a link are rewritten and those in its definition's label are not, so the
///   reference stays text.
fn undo_html<S, M>(
    setext: Option<String>,
    buffer: &str,
    events: &[Spanned<'_>],
    sentinels: Sentinels,
    keeps: &Keeps<S, M>,
) -> Option<String>
where
    S: Fn(&Range<usize>) -> bool,
    M: Fn(usize) -> bool,
{
    let Some(sentinel) = sentinels.html else {
        return setext;
    };
    let (kept, undone) = html_spans(buffer, events, keeps);
    let rows = rows_after_tables(buffer, events, &keeps.mask, keeps.comments);
    if undone.is_empty() && rows.is_empty() {
        return setext;
    }
    let in_kept = |at: usize| {
        kept.get(kept.partition_point(|span| span.end <= at))
            .is_some_and(|span| span.start <= at)
    };
    // Every `<` in `span` but a mask's, a kept span's and a whole comment's.
    let angles = |span: &Range<usize>, at: &mut BTreeSet<usize>| {
        let text = buffer.get(span.clone()).unwrap_or_default();
        let mut comment_end = span.start;
        // Once no `-->` follows, none follows a later `<` either.
        let mut closes = keeps.comments;
        for (offset, _) in text.match_indices('<') {
            let offset = span.start + offset;
            if offset < comment_end || (keeps.mask)(offset) || in_kept(offset) {
                continue;
            }
            let rest = text.get(offset - span.start..).unwrap_or_default();
            let close = if closes && rest.starts_with("<!--") {
                let close = rest.find("-->");
                closes = close.is_some();
                close
            } else {
                None
            };
            match close {
                Some(close) => comment_end = offset + close + 3,
                None => {
                    at.insert(offset);
                }
            }
        }
    };
    let mut at = BTreeSet::new();
    for span in &undone {
        angles(span, &mut at);
    }
    at.extend(rows.iter().copied());
    if at.is_empty() {
        return setext;
    }
    let undone = at.clone();
    // Each level of nested images reads its label again. Past this many bytes
    // the rest stays as it is, so that many levels don't take quadratic time.
    let mut left = 16 * buffer.len();
    for pair in events.windows(2) {
        if let [
            (Event::Start(Container::Link { .. } | Container::Image { .. }), link),
            (Event::LinkDefinition, definition),
        ] = pair
            && link.len() <= left
            && !link.is_empty()
            && undone.range(link.clone()).next().is_some()
        {
            left -= link.len();
            angles(link, &mut at);
            let label = definition.start..after_label(buffer, definition.clone()).start;
            angles(&label, &mut at);
        }
    }
    let mut out = setext.unwrap_or_else(|| buffer.to_string());
    let mut bytes = [0; 4];
    let sentinel = sentinel.encode_utf8(&mut bytes);
    for offset in at {
        if out.get(offset..=offset) == Some("<") {
            out.replace_range(offset..=offset, sentinel);
        }
    }
    for offset in rows {
        if out
            .as_bytes()
            .get(offset)
            .is_some_and(u8::is_ascii_punctuation)
        {
            out.replace_range(offset..=offset, sentinel);
        }
    }
    Some(out)
}

/// A run as [`undo_setext`] and [`undo_html`] rewrote it, next to the
/// run as it was. Every rewrite keeps every offset.
struct Rewrite<'r> {
    buffer: &'r str,
    original: &'r str,
    sentinels: Sentinels,
}

impl Rewrite<'_> {
    /// Put back the markers overwritten in every string `event` carries.
    ///
    /// Text that is the buffer at its span, as nearly all text is, is the
    /// original at that span: restored by position, so a sentinel the author
    /// wrote, or a reference decoded to one, stays as it is. Anything else --
    /// an escape's text, a code span's content, a title, which a reference
    /// link takes from a definition anywhere in the run -- is restored by
    /// character, for the sentinels that occur nowhere else.
    fn restore<'e>(&self, event: Event<'e>, span: &Range<usize>) -> Event<'e> {
        let fix = |value| restore(value, self.sentinels);
        match event {
            Event::Text(content) if self.buffer.get(span.clone()) == Some(&*content) => {
                match self.original.get(span.clone()) {
                    Some(original) if original != &*content => {
                        Event::Text(Cow::Owned(original.to_owned()))
                    }
                    _ => Event::Text(content),
                }
            }
            Event::Text(content) => Event::Text(fix(content)),
            Event::Code(content) => Event::Code(fix(content)),
            Event::Html(content) => Event::Html(fix(content)),
            Event::InlineHtml(content) => Event::InlineHtml(fix(content)),
            Event::Start(Container::Link { destination, title }) => Event::Start(Container::Link {
                destination: fix(destination),
                title: fix(title),
            }),
            Event::Start(Container::Image { destination, title }) => {
                Event::Start(Container::Image {
                    destination: fix(destination),
                    title: fix(title),
                })
            }
            Event::Start(Container::CodeBlock { info }) => Event::Start(Container::CodeBlock {
                info: info.map(fix),
            }),
            other => other,
        }
    }
}

/// `value` with each of the [`Sentinels`] replaced by the marker it stands for.
fn restore(value: Cow<'_, str>, sentinels: Sentinels) -> Cow<'_, str> {
    let sentinel_of = |c: char| sentinels.pairs().find(|&(sentinel, _)| sentinel == c);
    if !value.contains(|c| sentinel_of(c).is_some()) {
        return value;
    }
    Cow::Owned(
        value
            .chars()
            .map(|c| sentinel_of(c).map_or(c, |(_, marker)| marker))
            .collect(),
    )
}

/// The part of a link reference definition after its label: `/dest "title"`
/// of `[r]: /dest "title"`.
///
/// The label is not the destination's or the title's, and a tag in it would
/// otherwise be the first one found for them. It ends at the first `]` that
/// is not escaped, read in the masked text, where no tag can hide one.
fn after_label(masked: &str, span: Range<usize>) -> Range<usize> {
    let Some(text) = masked.get(span.clone()) else {
        return span;
    };
    let mut escaped = false;
    for (offset, byte) in text.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b']' => return span.start + offset + 1..span.end,
            _ => {}
        }
    }
    span
}

/// Every text descendant of a node, concatenated.
///
/// An image's `alt` only when [`Builder::image_alt`] cannot find its label;
/// upstream's is the label's source (#96).
fn collect_text(node: &Node<'_>) -> String {
    let mut out = String::new();
    for child in node.walk() {
        if let Some(Value::String(text)) = child.get("content") {
            out.push_str(text);
        }
    }
    out
}

/// Whether a link or image may point at `destination`.
///
/// Ports markdown-it's `validateLink`, which upstream relies on to keep script
/// out of `href` and `src`: no `javascript:`, `vbscript:`, `file:` or `data:`
/// URL, except a `data:` URL of a GIF, PNG, JPEG or WebP image. markdown-it
/// checks the percent-encoded destination, in which no tab, newline or other
/// control character survives, and that encoded form is what its syntax tree
/// holds. The syntax tree here keeps the destination as written
/// (`DIVERGENCES.md` entry 17); only the transform encodes it. A browser drops
/// those characters from a URL before reading its scheme, so they are dropped
/// before the check too. That refuses a few destinations upstream renders
/// encoded, such as `java\tscript:x` (upstream: `java%09script:x`), and it has
/// to (#93): checking the encoded form instead would leave `java\tscript:x` in
/// the tree's `href`, where a host or a `transform` hook that reads the node
/// would hand a browser a script link.
fn safe_destination(destination: &str) -> bool {
    /// The longest prefix compared, `data:image/jpeg;`.
    const PREFIX: usize = 16;
    let head: String = destination
        .trim_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\n' | '\r'))
        .take(PREFIX)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    let unsafe_scheme = ["javascript:", "vbscript:", "file:", "data:"]
        .iter()
        .any(|scheme| head.starts_with(scheme));
    !unsafe_scheme
        || ["gif", "png", "jpeg", "webp"]
            .iter()
            .any(|format| head.starts_with(&format!("data:image/{format};")))
}

fn is_cell(node: &Node<'_>) -> bool {
    matches!(node.node_type, NodeType::Td | NodeType::Th)
}

/// Whether a container kind is inline.
const fn is_inline(kind: ContainerKind) -> bool {
    matches!(
        kind,
        ContainerKind::Emphasis
            | ContainerKind::Strong
            | ContainerKind::Strikethrough
            | ContainerKind::Link
            | ContainerKind::Image
    )
}

/// The nested tag whose placeholder starts the content of `span`, if one does.
///
/// An HTML block line or a code line may begin with indentation the tokenizer
/// kept, so whitespace before the placeholder is allowed.
fn nested_at<'t>(source: &str, tags: &'t [TagSpan], span: &Range<usize>) -> Option<&'t TagSpan> {
    let tag = tag_from(tags, span.start)?;
    let lead = source.get(span.start..tag.outer.start)?;
    (tag.nested && tag.outer.start < span.end && lead.trim().is_empty()).then_some(tag)
}

/// The first tag that starts at or after `at`.
fn tag_from(tags: &[TagSpan], at: usize) -> Option<&TagSpan> {
    tags.get(tags.partition_point(|tag| tag.outer.start < at))
}

/// Whether a block tag the segmenter masked as `<? ... ?>` starts at `at`.
fn is_mask_start(tags: &[TagSpan], at: usize) -> bool {
    tag_from(tags, at).is_some_and(|tag| tag.nested && tag.outer.start == at)
}

/// Whether any tag overlaps `span`.
fn overlaps(tags: &[TagSpan], span: &Range<usize>) -> bool {
    tags.get(tags.partition_point(|tag| tag.outer.end <= span.start))
        .is_some_and(|tag| tag.outer.start < span.end)
}

/// Where `masked`, one line of a masked tag, occurs in `text` at or after
/// `from`.
///
/// A run of filler is as long as the tag's body on that line, so an occurrence
/// that runs on into more filler is part of a longer tag, not this one.
fn find_masked(text: &str, from: usize, masked: &str) -> Option<usize> {
    let mut start = from;
    while let Some(offset) = text.get(start..).and_then(|rest| rest.find(masked)) {
        let at = start + offset;
        let end = at + masked.len();
        let before = text.get(..at).and_then(|head| head.bytes().last());
        let after = text.get(end..).and_then(|tail| tail.bytes().next());
        let joined = (masked.starts_with('x') && before == Some(b'x'))
            || (masked.ends_with('x') && after == Some(b'x'));
        if !joined {
            return Some(at);
        }
        start = at + 1;
    }
    None
}

/// Drop the blank lines at the end of a code block's content.
fn trim_blank_lines(content: &mut String) {
    let end = content.trim_end().len();
    if end == 0 {
        content.clear();
        return;
    }
    let keep = content
        .get(end..)
        .and_then(|rest| rest.find('\n'))
        .map_or(content.len(), |offset| end + offset + 1);
    content.truncate(keep);
}

/// Strip a code span's backticks and apply CommonMark's one-space rule.
///
/// Read from the source rather than taken from the tokenizer, because a tag
/// inside a code span was masked and must come back literal -- which is also
/// what markdown-it does, since its code rule consumes the span before its tag
/// rule can look inside.
fn code_span_content(span: &str) -> String {
    let ticks = span.bytes().take_while(|&byte| byte == b'`').count();
    let inner = span
        .get(ticks..span.len().saturating_sub(ticks))
        .unwrap_or(span)
        .replace('\n', " ");
    if inner.len() >= 2
        && inner.starts_with(' ')
        && inner.ends_with(' ')
        && !inner.trim().is_empty()
    {
        return inner
            .get(1..inner.len().saturating_sub(1))
            .unwrap_or(&inner)
            .to_string();
    }
    inner
}

/// Resolve CommonMark backslash escapes.
///
/// Only needed on the path that reads text back out of the source, which is the
/// path a run containing a tag takes.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match characters.next() {
            Some(next) if next.is_ascii_punctuation() => out.push(next),
            Some(next) => {
                out.push('\\');
                out.push(next);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The runs of non-blank lines in `span`, each line trimmed of surrounding
/// whitespace, as byte ranges into `source`.
///
/// markdown-it ends a paragraph at a blank line and strips each line's
/// leading and trailing whitespace, so an HTML block that spans a blank line
/// -- a comment written across one, say -- is two paragraphs there.
fn paragraph_runs(source: &str, span: &Range<usize>) -> Vec<Vec<Range<usize>>> {
    let text = source.get(span.clone()).unwrap_or("");
    let mut runs: Vec<Vec<Range<usize>>> = Vec::new();
    let mut current: Vec<Range<usize>> = Vec::new();
    let mut offset = span.start;
    for line in text.split_inclusive('\n') {
        let start = offset + (line.len() - line.trim_start().len());
        let end = offset + line.trim_end().len();
        offset += line.len();
        if start >= end {
            if !current.is_empty() {
                runs.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(start..end);
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}
