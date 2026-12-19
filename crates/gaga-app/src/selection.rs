//! Archive paths are UTF-8 with literal '/' separators on every platform.
//! Compile only the glob syntax below, never an arbitrary regular expression.
use crate::{
    ArchiveOptions, CancellationToken, Entry, EntryKind, Error, ErrorKind, OperationContext,
    Progress, ReadReport, Result,
    archive::{Source, with_reader},
    local::limit,
};
use gaga_core::{ReadEntry, Reader, check_path};
use regex::RegexSet;
use std::{collections::BTreeSet, iter::Peekable, str::Chars};

/// A reusable union of exact paths, directory trees and glob patterns.
/// An empty selection means the entire archive. Results are in index order.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    exact: BTreeSet<String>,
    patterns: Option<RegexSet>,
    // Limit scanning to a literal directory when all globs share one.
    directory: String,
}

fn invalid() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "invalid archive glob. Use literal mode for exact names",
    )
}

fn escaped(chars: &mut Peekable<Chars<'_>>) -> Result<char> {
    chars
        .next()
        .filter(|c| matches!(c, '*' | '?' | '[' | ']' | '-' | '!'))
        .ok_or_else(invalid)
}

fn class(chars: &mut Peekable<Chars<'_>>, re: &mut String) -> Result<()> {
    use std::fmt::Write;
    let negative = chars.next_if_eq(&'!').is_some();
    re.push_str(if negative { "[[^" } else { "[[" });
    let mut any = false;
    loop {
        let c = chars.next().ok_or_else(invalid)?;
        if c == ']' {
            if !any {
                return Err(invalid());
            }
            break;
        }
        // A literal hyphen belongs at either edge or must be escaped.
        // Emit a raw '-' only between two validated range endpoints, so
        // a glob can never introduce the regex set difference operator.
        if c == '-' && any && chars.peek() != Some(&']') {
            return Err(invalid());
        }
        let start = if c == '\\' { escaped(chars)? } else { c };
        write!(re, "\\x{{{:x}}}", start as u32).unwrap();
        if c != '-' && chars.peek() == Some(&'-') && chars.clone().nth(1) != Some(']') {
            chars.next();
            let end = match chars.next().ok_or_else(invalid)? {
                '\\' => escaped(chars)?,
                '-' => return Err(invalid()),
                end => end,
            };
            if start > end {
                return Err(invalid());
            }
            write!(re, "-\\x{{{:x}}}", end as u32).unwrap();
        }
        any = true;
    }
    // Intersect after negation, even when the range itself includes '/'.
    re.push_str("]&&[^/]]");
    Ok(())
}

// Return the unescaped literal prefix and, for globs, an anchored matcher.
fn compile(path: &str) -> Result<(String, Option<String>)> {
    if path.len() > 2 * 65535 {
        return Err(limit("bound archive pattern"));
    }
    let mut literal = String::new();
    let mut pattern = String::from(r"\A");
    let mut glob = false;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() || matches!(part, "." | "..") || part.contains('\0') {
            return Err(invalid());
        }
        if part == "**" {
            glob = true;
            pattern.push_str(if parts.peek().is_some() {
                "(?:[^/]+/)*"
            } else {
                "(?s:.*)"
            });
            continue;
        }
        let mut chars = part.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' if chars.peek() == Some(&'*') => return Err(invalid()),
                '*' => {
                    glob = true;
                    pattern.push_str("[^/]*");
                }
                '?' => {
                    glob = true;
                    pattern.push_str("[^/]");
                }
                '[' => {
                    glob = true;
                    class(&mut chars, &mut pattern)?;
                }
                _ => {
                    let c = if c == '\\' { escaped(&mut chars)? } else { c };
                    if !glob {
                        literal.push(c);
                    }
                    if r".^$|()[]{}*+?".contains(c) {
                        pattern.push('\\');
                    }
                    pattern.push(c);
                }
            }
        }
        if parts.peek().is_some() {
            pattern.push('/');
            if !glob {
                literal.push('/');
            }
        }
    }
    pattern.push_str(r"\z");
    Ok((literal, glob.then_some(pattern)))
}

impl Selection {
    /// Interpret wildcards in archive paths. Backslash quotes metacharacters.
    pub fn new(paths: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self> {
        let mut selection = Self::default();
        let mut patterns = Vec::new();
        for path in paths {
            let (prefix, pattern) = compile(path.as_ref())?;
            if let Some(pattern) = pattern {
                let dir = prefix.rsplit_once('/').map_or("", |(d, _)| d);
                // A glob prefix only narrows the scan. An impossible path
                // must not be reported as corrupt archive metadata.
                if patterns.is_empty() && !dir.is_empty() && check_path(dir).is_ok() {
                    selection.directory = dir.to_owned();
                } else if dir != selection.directory {
                    selection.directory.clear();
                }
                patterns.push(pattern);
            } else {
                check_path(&prefix)?;
                selection.exact.insert(prefix);
            }
        }
        if !patterns.is_empty() {
            selection.patterns = Some(RegexSet::new(patterns).map_err(|e| match e {
                regex::Error::CompiledTooBig(_) => limit("compile archive globs"),
                _ => invalid(),
            })?);
        }
        Ok(selection)
    }

    /// Use for paths supplied by an index, including literal '*' or '['.
    pub fn literal(paths: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self> {
        let mut selection = Self::default();
        for path in paths {
            check_path(path.as_ref())?;
            selection.exact.insert(path.as_ref().to_owned());
        }
        Ok(selection)
    }

    pub(crate) fn all(&self) -> bool {
        self.exact.is_empty() && self.patterns.is_none()
    }

    pub(crate) fn visit<'a>(
        &self,
        reader: &Reader<'a, Source>,
        token: &CancellationToken,
        mut visit: impl FnMut(ReadEntry<'a, Source>) -> Result<()>,
    ) -> Result<()> {
        // Resolve every explicit path before emitting anything. File-only
        // selections use indexed lookups even when several paths are given.
        let mut exact = Vec::new();
        let mut subtrees = BTreeSet::new();
        for path in &self.exact {
            token.check()?;
            let item = reader.item(path)?;
            if item.metadata().kind == EntryKind::Directory {
                subtrees.insert(format!("{path}/"));
            }
            exact.push(item);
        }
        if self.patterns.is_none() && !exact.is_empty() {
            if subtrees.is_empty() {
                for item in exact {
                    token.check()?;
                    visit(item)?;
                }
                return Ok(());
            }
            if exact.len() == 1 {
                let item = exact.pop().unwrap();
                let mut entries = reader.entries(&item.metadata().path)?;
                visit(item)?;
                while let Some(item) = entries.next_item() {
                    token.check()?;
                    visit(item?)?;
                }
                return Ok(());
            }
        }
        let directory = if self.exact.is_empty() {
            &self.directory
        } else {
            ""
        };
        let mut entries = reader.entries(directory)?;
        let mut found = false;
        while let Some(item) = entries.next_item() {
            token.check()?;
            let item = item?;
            let path = &item.metadata().path;
            if self.all()
                || self.exact.contains(path)
                || self.patterns.as_ref().is_some_and(|p| p.is_match(path))
                || (!subtrees.is_empty()
                    && path
                        .match_indices('/')
                        .any(|(i, _)| subtrees.contains(&path[..=i])))
            {
                found = true;
                visit(item)?;
            }
        }
        if !found && !self.all() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "no matching archive entries",
            ));
        }
        Ok(())
    }

    /// List matching entries, including from an offline index.
    pub fn list(
        &self,
        options: &ArchiveOptions,
        ctx: &mut OperationContext<'_>,
        mut visit: impl FnMut(&Entry) -> Result<()>,
    ) -> Result<ReadReport> {
        let token = ctx.cancellation.clone();
        with_reader(options, &token, true, |reader| {
            let mut progress = Progress::default();
            self.visit(reader, &token, |item| {
                token.check()?;
                visit(item.metadata())?;
                progress.completed_entries += 1;
                ctx.report(progress)
            })?;
            Ok(ReadReport {
                pairing: reader.pairing(),
                root_digest: reader.root_digest(),
                info: reader.info().clone(),
                progress,
            })
        })
    }
}
