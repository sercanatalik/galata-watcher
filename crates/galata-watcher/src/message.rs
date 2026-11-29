//! A message, written once and rendered twice: as plain text, which is what
//! the alert history keeps and galata-desk shows, and as the HTML subset
//! Telegram accepts, which is what is sent.
//!
//! The plain rendering is the message's wording. The HTML rendering adds
//! only emphasis, an icon and aligned tables, so the two never say
//! different things.
//!
//! A table is a quote block of monospaced lines, one `<code>` per row, not
//! `<pre>`: Telegram draws a copy button over the corner of a `<pre>` block,
//! which hides the figures of a narrow one. Every piece of text is escaped for HTML here, so a
//! level's note or a market name can never break the markup.

/// One stretch of a line.
#[derive(Debug, Clone, PartialEq)]
pub enum Span {
    Text(String),
    Bold(String),
    Italic(String),
    /// A figure: monospaced in Telegram.
    Code(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Line(Vec<Span>),
    /// A section's name: `Open positions:` in plain text, bold in HTML.
    Heading(String),
    /// Rows of cells. Plain text joins a row's non-empty cells with one
    /// space; HTML pads them into columns `gap` spaces apart. Rows are
    /// already cut to fit, if the table has a bound.
    Table { rows: Vec<Vec<String>>, align: Vec<Align>, gap: usize },
}

/// A table's bound: no padded row longer than `width` characters, made so
/// by cutting the cells of column `shrink` from their end, marked `…`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    pub width: usize,
    pub shrink: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Message {
    /// Shown before the first line in HTML only.
    icon: Option<&'static str>,
    blocks: Vec<Block>,
}

impl Message {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn line(mut self, spans: Vec<Span>) -> Self {
        self.blocks.push(Block::Line(spans));
        self
    }

    pub fn heading(mut self, name: impl Into<String>) -> Self {
        self.blocks.push(Block::Heading(name.into()));
        self
    }

    /// `align` names each column's alignment; a column past its end is
    /// left-aligned. Columns are two spaces apart.
    pub fn table(self, rows: Vec<Vec<String>>, align: &[Align]) -> Self {
        self.table_spaced(rows, align, 2)
    }

    /// A table whose columns are `gap` spaces apart, for rows that must fit
    /// a phone's width.
    pub fn table_spaced(mut self, rows: Vec<Vec<String>>, align: &[Align], gap: usize) -> Self {
        if !rows.is_empty() {
            self.blocks.push(Block::Table { rows, align: align.to_vec(), gap });
        }
        self
    }

    /// A table whose padded rows are no longer than `fit.width`: where they
    /// would be, the cells of column `fit.shrink` are cut from their end and
    /// end with `…`. Figures in the other columns are never cut.
    pub fn table_fit(self, rows: Vec<Vec<String>>, align: &[Align], gap: usize, fit: Fit) -> Self {
        let rows = fit_rows(rows, align, gap, fit);
        self.table_spaced(rows, align, gap)
    }

    pub fn plain(&self) -> String {
        let mut lines = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Line(spans) => lines.push(
                    spans
                        .iter()
                        .map(|s| match s {
                            Span::Text(t) | Span::Bold(t) | Span::Italic(t) | Span::Code(t) => t.as_str(),
                        })
                        .collect(),
                ),
                Block::Heading(name) => lines.push(format!("{name}:")),
                Block::Table { rows, .. } => {
                    for row in rows {
                        let cells: Vec<&str> = row.iter().map(String::as_str).filter(|c| !c.is_empty()).collect();
                        lines.push(cells.join(" "));
                    }
                }
            }
        }
        lines.join("\n")
    }

    pub fn html(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for (i, block) in self.blocks.iter().enumerate() {
            match block {
                Block::Line(spans) => {
                    let mut line: String = spans
                        .iter()
                        .map(|s| match s {
                            Span::Text(t) => escape(t),
                            Span::Bold(t) => format!("<b>{}</b>", escape(t)),
                            Span::Italic(t) => format!("<i>{}</i>", escape(t)),
                            Span::Code(t) => format!("<code>{}</code>", escape(t)),
                        })
                        .collect();
                    if i == 0
                        && let Some(icon) = self.icon
                    {
                        line = format!("{icon} {line}");
                    }
                    lines.push(line);
                }
                Block::Heading(name) => lines.push(format!("<b>{}</b>", escape(name))),
                Block::Table { rows, align, gap } => {
                    let rows: Vec<String> = columns(rows, align, *gap)
                        .lines()
                        .map(|row| format!("<code>{}</code>", escape(row)))
                        .collect();
                    lines.push(format!("<blockquote>{}</blockquote>", rows.join("\n")));
                }
            }
        }
        lines.join("\n")
    }
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Whether row `r` has a non-empty cell after column `c`.
fn more_after(r: &[String], c: usize) -> bool {
    r.iter().skip(c + 1).any(|s| !s.is_empty())
}

/// Each column's width. A left-aligned cell with nothing after it in its
/// row does not widen its column: it is the row's end and pads nothing, so
/// a group's name on a row of its own does not push the figures aside.
fn widths(rows: &[Vec<String>], align: &[Align]) -> Vec<usize> {
    let n = rows.iter().map(Vec::len).max().unwrap_or(0);
    (0..n)
        .map(|c| {
            let left = align.get(c).copied().unwrap_or(Align::Left) == Align::Left;
            rows.iter()
                .filter(|r| !left || c + 1 == n || more_after(r, c))
                .filter_map(|r| r.get(c))
                .map(|s| chars(s))
                .max()
                .unwrap_or(0)
        })
        .collect()
}

/// `s` cut to `max` characters, ending with `…` when cut.
fn cut(s: &str, max: usize) -> String {
    if chars(s) <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `rows` with column `fit.shrink` cut so that no padded row is longer than
/// `fit.width`.
fn fit_rows(mut rows: Vec<Vec<String>>, align: &[Align], gap: usize, fit: Fit) -> Vec<Vec<String>> {
    let c = fit.shrink;
    let w = widths(&rows, align);
    if c >= w.len() {
        return rows;
    }
    let others: usize = w.iter().enumerate().filter(|(i, _)| *i != c).map(|(_, x)| x).sum::<usize>() + gap * (w.len() - 1);
    let within = fit.width.saturating_sub(others);
    // Where column `c` starts, once cut.
    let start = w[..c].iter().sum::<usize>() + gap * c;
    let alone = fit.width.saturating_sub(start);
    for r in &mut rows {
        let limit = if more_after(r, c) { within } else { alone };
        if let Some(cell) = r.get_mut(c) {
            *cell = cut(cell, limit);
        }
    }
    rows
}

/// Rows padded into columns, `gap` spaces apart. Empty cells keep their column.
fn columns(rows: &[Vec<String>], align: &[Align], gap: usize) -> String {
    let widths = widths(rows, align);
    let n = widths.len();
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = (0..n)
                .map(|c| {
                    let cell = row.get(c).map_or("", String::as_str);
                    let pad = widths[c].saturating_sub(chars(cell));
                    match align.get(c).copied().unwrap_or(Align::Left) {
                        Align::Left => format!("{cell}{}", " ".repeat(pad)),
                        Align::Right => format!("{}{cell}", " ".repeat(pad)),
                    }
                })
                .collect();
            cells.join(&" ".repeat(gap)).trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The three characters Telegram's HTML needs escaped.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn text(s: impl Into<String>) -> Span {
    Span::Text(s.into())
}
pub fn bold(s: impl Into<String>) -> Span {
    Span::Bold(s.into())
}
pub fn italic(s: impl Into<String>) -> Span {
    Span::Italic(s.into())
}
pub fn code(s: impl Into<String>) -> Span {
    Span::Code(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_drops_the_emphasis_and_html_keeps_it() {
        let m = Message::new().icon("🔴").line(vec![bold("BTC stop-loss filled"), text(": sold "), code("0.5")]);
        assert_eq!(m.plain(), "BTC stop-loss filled: sold 0.5");
        assert_eq!(m.html(), "🔴 <b>BTC stop-loss filled</b>: sold <code>0.5</code>");
    }

    #[test]
    fn text_is_escaped_in_html_only() {
        let m = Message::new().line(vec![text("support <58k> & "), bold("a<b")]);
        assert_eq!(m.plain(), "support <58k> & a<b");
        assert_eq!(m.html(), "support &lt;58k&gt; &amp; <b>a&lt;b</b>");
    }

    #[test]
    fn a_table_is_words_in_plain_text_and_columns_in_html() {
        let rows = vec![
            vec!["24h".to_string(), "+$1,235".to_string()],
            vec!["All-time".to_string(), "+$18,870".to_string()],
            vec!["Closed / other".to_string(), String::new(), "-$5".to_string()],
        ];
        let m = Message::new().heading("Windows").table(rows, &[Align::Left, Align::Right, Align::Right]);
        assert_eq!(m.plain(), "Windows:\n24h +$1,235\nAll-time +$18,870\nClosed / other -$5");
        assert_eq!(
            m.html(),
            "<b>Windows</b>\n<blockquote><code>24h              +$1,235</code>\n\
             <code>All-time        +$18,870</code>\n<code>Closed / other            -$5</code></blockquote>"
        );
    }

    fn longest(m: &Message) -> usize {
        m.html()
            .lines()
            .filter_map(|l| l.split("<code>").nth(1)?.split("</code>").next())
            .map(chars)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn a_bounded_table_cuts_its_shrinkable_column_to_the_bound() {
        let rows = vec![
            vec!["a_very_long_market_name".to_string(), "L".into(), "+$1,235".into()],
            vec!["BTC".to_string(), "S".into(), "-$140".into()],
        ];
        let m = Message::new().table_fit(rows, &[Align::Left, Align::Left, Align::Right], 1, Fit { width: 20, shrink: 0 });
        assert_eq!(m.plain(), "a_very_lo… L +$1,235\nBTC S -$140");
        assert_eq!(longest(&m), 20);
        assert!(m.html().contains("+$1,235") && m.html().contains("-$140"), "figures are never cut");
    }

    #[test]
    fn a_name_alone_on_its_row_does_not_widen_its_column() {
        let rows = vec![vec!["owner_alias_long".to_string()], vec![" BTC".to_string(), "L".into(), "+$9".into()]];
        let m = Message::new().table_fit(rows, &[Align::Left, Align::Left, Align::Right], 1, Fit { width: 32, shrink: 0 });
        assert_eq!(m.html(), "<blockquote><code>owner_alias_long</code>\n<code> BTC L +$9</code></blockquote>");
    }

    #[test]
    fn a_name_alone_is_cut_only_past_the_whole_width() {
        let rows = vec![vec!["x".repeat(40)], vec!["BTC".to_string(), "+$9".into()]];
        let m = Message::new().table_fit(rows, &[Align::Left, Align::Right], 1, Fit { width: 32, shrink: 0 });
        assert_eq!(longest(&m), 32);
    }

    #[test]
    fn a_table_within_its_bound_is_unchanged() {
        let rows = vec![vec!["BTC".to_string(), "+$9".into()]];
        let fit = Message::new().table_fit(rows.clone(), &[Align::Left, Align::Right], 2, Fit { width: 32, shrink: 0 });
        assert_eq!(fit, Message::new().table(rows, &[Align::Left, Align::Right]));
    }

    #[test]
    fn an_empty_table_adds_nothing() {
        assert_eq!(Message::new().line(vec![text("a")]).table(vec![], &[]).plain(), "a");
    }
}
