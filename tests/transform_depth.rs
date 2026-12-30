//! The bound on the depth of the transform holds on the stack of a thread.

use std::sync::Arc;

use accent_proust::builtins;
use accent_proust::parse::parse;
use accent_proust::render::render;
use accent_proust::renderable::{RenderableTreeNode, RenderableTreeNodes};
use accent_proust::transform::{MAX_TRANSFORM_DEPTH, transform};

/// The default stack of a thread that Rust starts, which a test or a worker
/// of an async runtime runs on.
const STACK: usize = 2 * 1024 * 1024;

fn on_a_small_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(test)
        .expect("the thread starts")
        .join()
        .expect("the thread ends");
}

fn html(nodes: &[RenderableTreeNode]) -> String {
    nodes.iter().map(render).collect()
}

#[test]
fn tags_nested_past_the_limit_transform() {
    on_a_small_stack(|| {
        let depth = MAX_TRANSFORM_DEPTH + 88;
        let source = "{% if true %}\n".repeat(depth) + "a\n" + &"{% /if %}\n".repeat(depth);
        let document = parse(&source);
        let output = transform(&document, &builtins::config()).into_vec();
        assert_eq!(html(&output), "<article></article>", "cut at the limit");
    });
}

#[test]
fn a_partial_that_includes_itself_ends() {
    on_a_small_stack(|| {
        let mut config = builtins::config();
        let partial = parse("a\n\n{% partial file=\"self.md\" /%}\n");
        Arc::make_mut(&mut config.partials).insert("self.md".to_string(), partial);
        let document = parse("{% partial file=\"self.md\" /%}\n");
        let output: RenderableTreeNodes = transform(&document, &config);
        let paragraphs = html(&output.into_vec()).matches("<p>a</p>").count();
        // Each inclusion is some levels deep, so there are fewer than the limit.
        assert!(
            (10..MAX_TRANSFORM_DEPTH).contains(&paragraphs),
            "{paragraphs}"
        );
    });
}
