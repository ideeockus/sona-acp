//! Lines from a source the agent can write to: Pi's stdout and its session files.
//! Anything in the container can write there (G13), so a line never grows in the
//! control plane's memory past a limit.

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// Lines split on LF only: U+2028 and U+2029 are valid inside JSON strings.
pub struct BoundedLines<R> {
    source: BufReader<R>,
    limit: usize,
    line: Vec<u8>,
    /// Inside a line past `limit`, dropping it up to its line feed.
    skipping: bool,
}

impl<R: AsyncRead + Unpin> BoundedLines<R> {
    pub fn new(source: R, limit: usize) -> Self {
        Self {
            source: BufReader::new(source),
            limit,
            line: Vec::new(),
            skipping: false,
        }
    }

    /// The next line without its line feed, or `None` at the end. A line longer than
    /// the limit is skipped whole.
    ///
    /// Cancel-safe, so it can wait in `select!`: a partly read line stays buffered
    /// and the next call continues it.
    pub async fn next(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        loop {
            let buffer = self.source.fill_buf().await?;
            if buffer.is_empty() && self.line.is_empty() && !self.skipping {
                return Ok(None);
            }
            let (taken, ended) = match buffer.iter().position(|&b| b == b'\n') {
                Some(at) => (at + 1, true),
                None => (buffer.len(), buffer.is_empty()),
            };
            if !self.skipping {
                self.line.extend_from_slice(&buffer[..taken]);
                // The line feed does not count.
                let content = self.line.len() - usize::from(self.line.last() == Some(&b'\n'));
                if content > self.limit {
                    self.line = Vec::new();
                    self.skipping = true;
                }
            }
            self.source.consume(taken);
            if !ended || std::mem::take(&mut self.skipping) {
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn all(text: &str, limit: usize) -> Vec<String> {
        let mut lines = BoundedLines::new(text.as_bytes(), limit);
        let mut out = Vec::new();
        while let Some(line) = lines.next().await.unwrap() {
            out.push(String::from_utf8(line).unwrap());
        }
        out
    }

    #[tokio::test]
    async fn long_lines_are_skipped_whole() {
        assert_eq!(
            all("short\nmuch too long\nok\nalso far too long", 5).await,
            ["short", "ok"]
        );
        assert_eq!(all("a\n\nb", 5).await, ["a", "", "b"]);
        assert!(all("", 5).await.is_empty());
    }
}
