//! Built-in user-agent stylesheet: what a page looks like before its own CSS applies.

use crate::cascade::{OriginStylesheet, StyleOrigin};
use crate::syntax::parse_stylesheet;

const CSS: &str = r#"
body { margin: 8px; }
p, dl, ul, ol, pre, blockquote, figure { margin-top: 1em; margin-bottom: 1em; }
blockquote, figure { margin-left: 40px; margin-right: 40px; }
dd { margin-left: 40px; }
ul, ol { padding-left: 40px; }
ul ul, ul ol, ol ul, ol ol { margin-top: 0; margin-bottom: 0; }
h1 { font-size: 2em; margin-top: 0.67em; margin-bottom: 0.67em; font-weight: bold; }
h2 { font-size: 1.5em; margin-top: 0.83em; margin-bottom: 0.83em; font-weight: bold; }
h3 { font-size: 1.17em; margin-top: 1em; margin-bottom: 1em; font-weight: bold; }
h4 { margin-top: 1.33em; margin-bottom: 1.33em; font-weight: bold; }
h5 { font-size: 0.83em; margin-top: 1.67em; margin-bottom: 1.67em; font-weight: bold; }
h6 { font-size: 0.67em; margin-top: 2.33em; margin-bottom: 2.33em; font-weight: bold; }
b, strong, th { font-weight: bold; }
th, center { text-align: center; }
center > table, center > div { margin-left: auto; margin-right: auto; }
i, em, cite, var, dfn, address { font-style: italic; }
small, sub, sup { font-size: 0.83em; }
code, kbd, samp, tt, pre { font-family: monospace; }
code, kbd, samp, tt { font-size: 0.9em; }
pre { white-space: pre; font-size: 0.9em; }
pre code { font-size: 1em; }
u, ins { text-decoration: underline; }
a[href] { color: #0645ad; text-decoration: underline; }
mark { background-color: #ffff00; color: #000000; }
hr { border-top-width: 1px; border-color: #a0a0a0; margin-top: 0.5em; margin-bottom: 0.5em; }
td, th { padding: 1px; }
button, input, select, textarea {
    display: inline-block;
    box-sizing: content-box;
    padding: 2px 6px;
    border: 1px solid #767676;
    border-radius: 2px;
    background-color: #ffffff;
    color: #000000;
    font-size: 13.333px;
    font-weight: 400;
    text-align: left;
    overflow: hidden;
}
button, input[type="submit"], input[type="button"], input[type="reset"] {
    background-color: #efefef;
    text-align: center;
}
"#;

/// Lowest-priority stylesheet every document starts from.
#[must_use]
pub fn user_agent_stylesheet() -> OriginStylesheet {
    OriginStylesheet {
        origin: StyleOrigin::UserAgent,
        sheet: parse_stylesheet(CSS),
    }
}
