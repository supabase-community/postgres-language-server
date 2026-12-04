use std::fmt::Write;

use pgls_catalog::Snapshot;

pub(crate) trait ToHoverMarkdown {
    fn body_markdown_type(&self) -> &'static str {
        "plain"
    }

    fn footer_markdown_type(&self) -> &'static str {
        "plain"
    }

    fn hover_headline<W: Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<(), std::fmt::Error>;

    fn hover_body<W: Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error>; // returns true if something was written

    fn hover_footer<W: Write>(
        &self,
        writer: &mut W,
        snapshot: &Snapshot,
    ) -> Result<bool, std::fmt::Error>; // returns true if something was written
}

pub(crate) fn format_hover_markdown<T: ToHoverMarkdown>(
    item: &T,
    snapshot: &Snapshot,
) -> Result<String, std::fmt::Error> {
    let mut markdown = String::new();

    // Bold rather than a heading: editors that draw the markdown themselves, like Neovim, hide
    // the `**` but show a heading's `###`.
    write!(markdown, "**")?;
    item.hover_headline(&mut markdown, snapshot)?;
    write!(markdown, "**")?;
    markdown_newline(&mut markdown)?;

    write!(markdown, "```{}", item.body_markdown_type())?;
    markdown_newline(&mut markdown)?;
    item.hover_body(&mut markdown, snapshot)?;
    markdown_newline(&mut markdown)?;
    write!(markdown, "```")?;

    markdown_newline(&mut markdown)?;
    write!(markdown, "---  ")?;
    markdown_newline(&mut markdown)?;

    write!(markdown, "```{}", item.footer_markdown_type())?;
    markdown_newline(&mut markdown)?;
    item.hover_footer(&mut markdown, snapshot)?;
    markdown_newline(&mut markdown)?;
    write!(markdown, "```")?;

    Ok(markdown)
}

pub(crate) fn markdown_newline<W: Write>(writer: &mut W) -> Result<(), std::fmt::Error> {
    write!(writer, "  ")?;
    writeln!(writer)?;
    Ok(())
}
