//! **Drawing primitives and the vocabulary everything drawn speaks.**
//!
//! The bottom of the console's dependency order: `row` is the semantic row
//! everything tabular produces, `theme` names the colours it may be drawn in,
//! `text` measures it in terminal columns rather than characters, and `ui`
//! assembles the reusable elements built from all three.
//!
//! Nothing here knows about panes, keys or data sources. That is the point —
//! it is what the rest of the console draws WITH, so it must not depend on
//! what is being drawn.

pub mod row;
pub mod text;
pub mod theme;
pub mod ui;
