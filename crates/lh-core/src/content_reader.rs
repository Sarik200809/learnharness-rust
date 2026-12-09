//! Source-preserving Markdown/TeX boundaries for tool-authored content.
//!
//! parity: learnharness/src/core/content-reader.ts — spec 06 §2.10
//! (recovery inventory, lines 1128–1129).
//!
//! The TS original gets literal (code) ranges from the real
//! CommonMark+math grammar (mdast-util-from-markdown +
//! micromark-extension-math) and KaTeX membership/parse probes from KaTeX.
//! lh-core is pure and dependency-free here, so this port hand-rolls the
//! same scans: a small block/inline literal-range scanner (fences,
//! indented code, inline code spans, container prefixes), the probed
//! KaTeX command table (`tex_commands`), and a structural TeX
//! parseability check used only by the heal guard. Observable divergences
//! from the mdast/KaTeX originals are documented at each site; the span
//! partition itself (prose/code/math tiling the input) is exact.
//!
//! Indexing: TS indexes UTF-16 code units; this port indexes Unicode
//! scalar values (`Vec<char>`). Every delimiter, escape and whitespace
//! test in the original compares against ASCII or BMP code points that
//! never occur inside a surrogate pair, so astral text (emoji adjacent to
//! math) behaves identically; only numeric offsets differ.

use std::collections::HashSet;

pub use crate::tex_commands::known_tex_command;

/// One source span: `ContentSpan` (`content-reader.ts:9`).
#[derive(Debug, Clone, PartialEq)]
pub enum ContentSpan {
    Prose {
        raw: String,
    },
    Code {
        raw: String,
        escaped_fence: bool,
    },
    Math {
        raw: String,
        open: String,
        body: String,
        close: String,
        display: bool,
    },
}

impl ContentSpan {
    pub fn raw(&self) -> &str {
        match self {
            ContentSpan::Prose { raw } => raw,
            ContentSpan::Code { raw, .. } => raw,
            ContentSpan::Math { raw, .. } => raw,
        }
    }
    pub fn is_code(&self) -> bool {
        matches!(self, ContentSpan::Code { .. })
    }
    /// Raw length in chars (the port's index unit).
    pub fn raw_char_len(&self) -> usize {
        self.raw().chars().count()
    }
}

// ---------------------------------------------------------------- helpers

pub(crate) fn to_chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

pub(crate) fn slice_str(chars: &[char], lo: usize, hi: usize) -> String {
    let hi = hi.min(chars.len());
    let lo = lo.min(hi);
    chars[lo..hi].iter().collect()
}

/// JS `\s` character class.
pub(crate) fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim` (JS whitespace, both ends).
pub(crate) fn trim_js(s: &str) -> &str {
    s.trim_matches(js_is_space)
}

/// TS `escaped(text, i)` (`content-reader.ts:14`): odd run of backslashes
/// immediately before `i`.
pub(crate) fn escaped_at(chars: &[char], i: usize) -> bool {
    let mut n = 0;
    let mut j = i;
    while j > 0 {
        j -= 1;
        if chars[j] == '\\' {
            n += 1;
        } else {
            break;
        }
    }
    n % 2 == 1
}

pub(crate) fn run_len(chars: &[char], mut i: usize, c: char) -> usize {
    let mut n = 0;
    while i < chars.len() && chars[i] == c {
        n += 1;
        i += 1;
    }
    n
}

pub(crate) fn find_char(chars: &[char], from: usize, c: char) -> Option<usize> {
    (from..chars.len()).find(|&k| chars[k] == c)
}

pub(crate) fn starts_with_at(chars: &[char], at: usize, needle: &[char]) -> bool {
    at + needle.len() <= chars.len() && &chars[at..at + needle.len()] == needle
}

/// TS `blankLine` (`content-reader.ts:13`): `/^\r?\n[ \t]*\r?\n/` at `j`.
pub(crate) fn blank_line_at(chars: &[char], j: usize) -> bool {
    let mut k = j;
    if chars.get(k) == Some(&'\r') {
        k += 1;
    }
    if chars.get(k) != Some(&'\n') {
        return false;
    }
    k += 1;
    while matches!(chars.get(k), Some(' ') | Some('\t')) {
        k += 1;
    }
    if chars.get(k) == Some(&'\r') {
        k += 1;
    }
    chars.get(k) == Some(&'\n')
}

/// Index just after the last `\n` strictly before `i` (TS
/// `text.lastIndexOf("\n", i - 1) + 1`).
pub(crate) fn line_start(chars: &[char], i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    let mut j = i;
    while j > 0 {
        j -= 1;
        if chars[j] == '\n' {
            return j + 1;
        }
    }
    0
}

// ---------------------------------------------------------- literal ranges

#[derive(Debug, Clone, Copy, PartialEq)]
struct LiteralRange {
    start: usize,
    end: usize,
    escaped_fence: bool,
}

impl LiteralRange {
    fn new(start: usize, end: usize) -> Self {
        LiteralRange {
            start,
            end,
            escaped_fence: false,
        }
    }
}

/// Line cursor with CommonMark column/tab handling. `virt` counts columns
/// of a partially consumed tab still owed as spaces at `idx`.
#[derive(Clone)]
struct Cursor {
    idx: usize,
    col: usize,
    virt: usize,
}

impl Cursor {
    fn new(idx: usize) -> Self {
        Cursor {
            idx,
            col: 0,
            virt: 0,
        }
    }
    fn peek(&self, ch: &[char]) -> Option<char> {
        if self.virt > 0 {
            Some(' ')
        } else {
            ch.get(self.idx).copied()
        }
    }
    fn bump(&mut self, ch: &[char]) -> Option<char> {
        let c = self.peek(ch)?;
        if self.virt > 0 {
            self.virt -= 1;
            self.col += 1;
        } else {
            self.idx += 1;
            if c == '\t' {
                self.col += 4 - self.col % 4;
            } else {
                self.col += 1;
            }
        }
        Some(c)
    }
    /// Consume `n` columns of indentation (space/tab). On failure the
    /// cursor may have advanced part-way; callers restore a savepoint.
    fn advance_cols(&mut self, ch: &[char], n: usize, hi: usize) -> bool {
        let target = self.col + n;
        while self.col < target {
            if self.virt > 0 {
                self.virt -= 1;
                self.col += 1;
                continue;
            }
            if self.idx >= hi {
                return false;
            }
            match ch[self.idx] {
                ' ' => {
                    self.idx += 1;
                    self.col += 1;
                }
                '\t' => {
                    let w = 4 - self.col % 4;
                    let need = target - self.col;
                    self.idx += 1;
                    if w <= need {
                        self.col += w;
                    } else {
                        self.col = target;
                        self.virt = w - need;
                    }
                }
                _ => return false,
            }
        }
        true
    }
    /// Consume up to 3 columns of indent; returns columns consumed.
    fn skip_upto_3(&mut self, ch: &[char], hi: usize) -> usize {
        let start = self.col;
        while self.col - start < 3 {
            let save = self.clone();
            if !self.advance_cols(ch, 1, hi) {
                *self = save;
                break;
            }
        }
        self.col - start
    }
    fn indent_cols(&self, ch: &[char], hi: usize) -> usize {
        let mut probe = self.clone();
        let mut n = 0;
        loop {
            if !probe.advance_cols(ch, 1, hi) {
                break;
            }
            n += 1;
            if n > hi {
                break;
            }
        }
        n
    }
    fn rest_blank(&self, ch: &[char], hi: usize) -> bool {
        let mut k = self.idx;
        while k < hi {
            match ch[k] {
                ' ' | '\t' => k += 1,
                '\r' => return k == hi - 1,
                _ => return false,
            }
        }
        true
    }
    fn at_eol(&self, hi: usize) -> bool {
        self.virt == 0 && self.idx >= hi
    }
}

#[derive(Clone, Copy)]
enum Container {
    Quote,
    List { rel: usize },
}

fn line_blank(ch: &[char], lo: usize, hi: usize) -> bool {
    Cursor::new(lo).rest_blank(ch, hi)
}

fn match_containers(
    cur: &mut Cursor,
    containers: &[Container],
    ch: &[char],
    hi: usize,
    blank: bool,
) -> usize {
    let mut matched = 0;
    for c in containers {
        if blank {
            matched += 1;
            continue;
        }
        let save = cur.clone();
        let ok = match c {
            Container::Quote => {
                cur.skip_upto_3(ch, hi);
                if cur.peek(ch) == Some('>') {
                    cur.bump(ch);
                    let _ = cur.advance_cols(ch, 1, hi);
                    true
                } else {
                    false
                }
            }
            Container::List { rel } => cur.advance_cols(ch, *rel, hi),
        };
        if ok {
            matched += 1;
        } else {
            *cur = save;
            break;
        }
    }
    matched
}

/// Fence opening at `cur`: (char, run length, run start index).
fn fence_open(cur: &Cursor, ch: &[char], hi: usize) -> Option<(char, usize, usize)> {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    let fc = c.peek(ch)?;
    if fc != '`' && fc != '~' {
        return None;
    }
    if c.virt > 0 {
        return None;
    }
    let n = run_len(ch, c.idx, fc);
    if n < 3 {
        return None;
    }
    // Info string: a backtick fence's info may not contain backticks.
    if fc == '`' && ch[c.idx + n..hi].contains(&'`') {
        return None;
    }
    Some((fc, n, c.idx))
}

/// Fence closing line at `cur` for a fence of `fc`/`flen`. Returns the
/// range end (before a trailing `\r`, after trailing spaces/tabs).
fn fence_close(cur: &Cursor, ch: &[char], hi: usize, fc: char, flen: usize) -> Option<usize> {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.peek(ch) != Some(fc) || c.virt > 0 {
        return None;
    }
    let n = run_len(ch, c.idx, fc);
    if n < flen {
        return None;
    }
    let mut k = c.idx + n;
    while k < hi && (ch[k] == ' ' || ch[k] == '\t') {
        k += 1;
    }
    if k < hi && !(ch[k] == '\r' && k == hi - 1) {
        return None;
    }
    Some(trim_cr(ch, hi))
}

fn trim_cr(ch: &[char], hi: usize) -> usize {
    if hi > 0 && ch[hi - 1] == '\r' {
        hi - 1
    } else {
        hi
    }
}

fn is_atx(cur: &Cursor, ch: &[char], hi: usize) -> bool {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.peek(ch) != Some('#') || c.virt > 0 {
        return false;
    }
    let n = run_len(ch, c.idx, '#');
    if n > 6 {
        return false;
    }
    c.idx += n;
    matches!(c.peek(ch), None | Some(' ') | Some('\t')) || c.at_eol(hi)
}

fn thematic_at(cur: &Cursor, ch: &[char], hi: usize) -> bool {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.virt > 0 {
        return false;
    }
    let fc = match c.peek(ch) {
        Some(f @ ('-' | '_' | '*')) => f,
        _ => return false,
    };
    let mut n = 0;
    let mut k = c.idx;
    while k < hi {
        match ch[k] {
            x if x == fc => {
                n += 1;
                k += 1;
            }
            ' ' | '\t' => k += 1,
            '\r' => return n >= 3 && k == hi - 1,
            _ => return false,
        }
    }
    n >= 3
}

fn is_setext(cur: &Cursor, ch: &[char], hi: usize) -> bool {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.virt > 0 {
        return false;
    }
    let fc = match c.peek(ch) {
        Some(f @ ('=' | '-')) => f,
        _ => return false,
    };
    let n = run_len(ch, c.idx, fc);
    if n == 0 {
        return false;
    }
    let mut k = c.idx + n;
    while k < hi && (ch[k] == ' ' || ch[k] == '\t') {
        k += 1;
    }
    k == hi || (k == hi - 1 && ch[k] == '\r')
}

/// Try to parse a list marker at `cur`. On success returns the cursor at
/// item content, the total content offset relative to `cur`, and whether
/// the item is empty. Mirrors the CommonMark interruption rules the
/// oracle grammar applies (ordered lists interrupt a paragraph only at
/// 1; empty items never interrupt).
fn try_list(
    cur: &Cursor,
    ch: &[char],
    hi: usize,
    paragraph_open: bool,
) -> Option<(Cursor, usize, bool)> {
    let mut c = cur.clone();
    let indent_before = c.skip_upto_3(ch, hi);
    if c.virt > 0 {
        return None;
    }
    let start_col = c.col;
    let first = c.peek(ch)?;
    let mut ordered_num: Option<usize> = None;
    match first {
        '-' | '+' | '*' => {
            c.bump(ch);
        }
        '0'..='9' => {
            let mut v: usize = 0;
            let mut digits = 0;
            while let Some(d @ '0'..='9') = c.peek(ch) {
                if digits == 9 {
                    return None;
                }
                v = v * 10 + (d as usize - '0' as usize);
                c.bump(ch);
                digits += 1;
            }
            match c.peek(ch) {
                Some('.') | Some(')') => {
                    c.bump(ch);
                }
                _ => return None,
            }
            ordered_num = Some(v);
        }
        _ => return None,
    }
    let marker_w = c.col - start_col;
    match c.peek(ch) {
        None => {}
        Some(' ') | Some('\t') => {}
        _ => return None,
    }
    // Spaces after the marker (up to 5 probed; >4 uses the W+1 rule).
    let mut probe = c.clone();
    let mut spaces = 0usize;
    while spaces <= 4 && probe.advance_cols(ch, 1, hi) {
        spaces += 1;
    }
    let after_blank = {
        let mut p = c.clone();
        while p.advance_cols(ch, 1, hi) {}
        p.rest_blank(ch, hi)
    };
    if paragraph_open {
        if ordered_num == Some(0) || ordered_num.is_some_and(|v| v != 1) {
            return None;
        }
        if after_blank {
            return None;
        }
    }
    let rel = if after_blank || spaces > 4 {
        marker_w + 1
    } else {
        marker_w + spaces
    };
    let mut c2 = c.clone();
    if !c2.advance_cols(ch, rel - marker_w, hi) && !after_blank {
        // Marker followed by a tab partially consumed: virt covers it.
        if c2.virt == 0 {
            return None;
        }
    }
    Some((c2, indent_before + rel, after_blank))
}

struct FenceState {
    ch: char,
    len: usize,
    start: usize,
    last_hi: usize,
}

struct FlowState {
    runlen: usize,
    start: usize,
    last_hi: usize,
}

/// micromark mathFlow opening at `cur`: ($-run length, same-line close
/// end). A run of >= 2 `$` at <= 3 indent opens flow; a later run of at
/// least the opening length on the same line closes it mid-line.
fn flow_open(cur: &Cursor, ch: &[char], hi: usize) -> Option<(usize, Option<usize>)> {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.peek(ch) != Some('$') || c.virt > 0 {
        return None;
    }
    let n = run_len(ch, c.idx, '$');
    if n < 2 {
        return None;
    }
    let mut k = c.idx + n;
    let mut close_end = None;
    while k < hi {
        if ch[k] == '$' {
            let m = run_len(ch, k, '$');
            if m >= n {
                close_end = Some(k + m);
                break;
            }
            // A shorter $ run on the opener line (`$$e<f$`, `$$x $y$`)
            // keeps this a paragraph: micromark does not open flow.
            return None;
        }
        k += 1;
    }
    Some((n, close_end))
}

/// Does the line at `cur` start a block that interrupts a paragraph?
/// (Used for lazy continuation: a paragraph inside containers may be
/// continued by an unindented line only when nothing interrupts it.)
fn leaf_interrupts(cur: &Cursor, ch: &[char], hi: usize) -> bool {
    if fence_open(cur, ch, hi).is_some() || flow_open(cur, ch, hi).is_some() {
        return true;
    }
    if is_atx(cur, ch, hi) || thematic_at(cur, ch, hi) {
        return true;
    }
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.peek(ch) == Some('>') && c.virt == 0 {
        return true;
    }
    try_list(cur, ch, hi, true).is_some()
}

/// mathFlow closing line (only $s, run >= opening, trailing spaces).
fn flow_close_line(cur: &Cursor, ch: &[char], hi: usize, runlen: usize) -> Option<usize> {
    let mut c = cur.clone();
    c.skip_upto_3(ch, hi);
    if c.peek(ch) != Some('$') || c.virt > 0 {
        return None;
    }
    let n = run_len(ch, c.idx, '$');
    if n < runlen {
        return None;
    }
    let mut k = c.idx + n;
    while k < hi && (ch[k] == ' ' || ch[k] == '\t') {
        k += 1;
    }
    if k < hi && !(ch[k] == '\r' && k == hi - 1) {
        return None;
    }
    Some(trim_cr(ch, hi))
}

/// Block-level literal ranges (fenced/indented code) plus line starts
/// that interrupt a paragraph (inline-code barriers) and mathFlow
/// regions (micromark `$$` flow blocks own their content: no literal
/// ranges are reported inside them).
fn block_code_ranges(ch: &[char]) -> (Vec<LiteralRange>, Vec<usize>, Vec<LiteralRange>) {
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut lo = 0usize;
    for (i, &c) in ch.iter().enumerate() {
        if c == '\n' {
            lines.push((lo, i));
            lo = i + 1;
        }
    }
    lines.push((lo, ch.len()));

    let mut ranges: Vec<LiteralRange> = Vec::new();
    let mut regions: Vec<LiteralRange> = Vec::new();
    let mut barriers: Vec<usize> = Vec::new();
    let mut containers: Vec<Container> = Vec::new();
    let mut paragraph = false;
    let mut fence: Option<FenceState> = None;
    let mut flow: Option<FlowState> = None;
    let mut indented: Option<(usize, usize)> = None;

    'lines: for (lo, hi) in lines {
        let blank = line_blank(ch, lo, hi);
        let mut cur = Cursor::new(lo);
        let matched = match_containers(&mut cur, &containers, ch, hi, blank);

        // Lazy paragraph continuation: an unindented line that does not
        // interrupt the paragraph stays inside its containers.
        if !blank && paragraph && matched < containers.len() && !leaf_interrupts(&cur, ch, hi) {
            continue 'lines;
        }

        if let Some(fl) = &mut flow {
            if blank || matched == containers.len() {
                if !blank {
                    if let Some(end) = flow_close_line(&cur, ch, hi, fl.runlen) {
                        regions.push(LiteralRange::new(fl.start, end));
                        flow = None;
                        paragraph = false;
                        continue 'lines;
                    }
                }
                fl.last_hi = hi;
                continue 'lines;
            }
            let fl = flow.take().unwrap();
            regions.push(LiteralRange::new(fl.start, trim_cr(ch, fl.last_hi)));
            containers.truncate(matched);
        }

        if let Some(f) = &mut fence {
            if blank || matched == containers.len() {
                if !blank {
                    if let Some(end) = fence_close(&cur, ch, hi, f.ch, f.len) {
                        ranges.push(LiteralRange::new(f.start, end));
                        fence = None;
                        paragraph = false;
                        continue 'lines;
                    }
                }
                f.last_hi = hi;
                continue 'lines;
            }
            // A container ended without its marker: the fence closes
            // (unclosed) at its last content line. (mdast's token end
            // here occasionally includes one trailing newline more when
            // the fence opened on a container-marker line with no
            // content lines; that partition difference has no effect on
            // the math transforms.)
            let f = fence.take().unwrap();
            ranges.push(LiteralRange::new(f.start, trim_cr(ch, f.last_hi)));
            containers.truncate(matched);
        }

        if fence.is_none() {
            if let Some((start, last_hi)) = indented.take() {
                if blank {
                    indented = Some((start, last_hi));
                    continue 'lines;
                }
                if matched == containers.len() && cur.indent_cols(ch, hi) >= 4 {
                    indented = Some((start, hi));
                    continue 'lines;
                }
                ranges.push(LiteralRange::new(start, trim_cr(ch, last_hi)));
                // fall through: cur is reused for this line below
            }
        }

        if !blank {
            containers.truncate(matched);
        }
        if blank || cur.rest_blank(ch, hi) {
            paragraph = false;
            continue 'lines;
        }

        // Open new containers (blockquote / list) as far as they nest.
        let mut opened_new = false;
        loop {
            // Blockquote: <=3 indent, '>', optional one space.
            {
                let save = cur.clone();
                cur.skip_upto_3(ch, hi);
                if cur.peek(ch) == Some('>') && cur.virt == 0 {
                    cur.bump(ch);
                    let _ = cur.advance_cols(ch, 1, hi);
                    containers.push(Container::Quote);
                    opened_new = true;
                    continue;
                }
                cur = save;
            }
            if thematic_at(&cur, ch, hi) {
                break;
            }
            if let Some((next, rel, empty)) = try_list(&cur, ch, hi, paragraph) {
                cur = next;
                containers.push(Container::List { rel });
                opened_new = true;
                if empty {
                    paragraph = false;
                }
                continue;
            }
            break;
        }
        if opened_new {
            barriers.push(lo);
            paragraph = false;
        }
        if cur.rest_blank(ch, hi) {
            paragraph = false;
            continue 'lines;
        }

        if let Some((runlen, same_line_close)) = flow_open(&cur, ch, hi) {
            barriers.push(lo);
            match same_line_close {
                Some(end) => {
                    regions.push(LiteralRange::new(lo, end));
                    paragraph = true;
                }
                None => {
                    flow = Some(FlowState {
                        runlen,
                        start: lo,
                        last_hi: hi,
                    });
                    paragraph = false;
                }
            }
            continue 'lines;
        }
        if let Some((fc, flen, fstart)) = fence_open(&cur, ch, hi) {
            barriers.push(lo);
            fence = Some(FenceState {
                ch: fc,
                len: flen,
                start: fstart,
                last_hi: hi,
            });
            paragraph = false;
            continue 'lines;
        }
        if !paragraph && cur.indent_cols(ch, hi) >= 4 {
            // mdast anchors an indented code node after its container
            // prefixes (the list/quote indent belongs to the container,
            // the remaining indent to the code raw).
            indented = Some((cur.idx, hi));
            paragraph = false;
            continue 'lines;
        }
        if is_atx(&cur, ch, hi) {
            barriers.push(lo);
            barriers.push(hi);
            paragraph = false;
            continue 'lines;
        }
        if thematic_at(&cur, ch, hi) {
            barriers.push(lo);
            barriers.push(hi);
            paragraph = false;
            continue 'lines;
        }
        if paragraph && is_setext(&cur, ch, hi) {
            barriers.push(lo);
            paragraph = false;
            continue 'lines;
        }
        paragraph = true;
    }

    if let Some(f) = fence.take() {
        // Unclosed at EOF: the mdast token runs to the end of input.
        ranges.push(LiteralRange::new(f.start, ch.len()));
    }
    if let Some(fl) = flow.take() {
        regions.push(LiteralRange::new(fl.start, trim_cr(ch, fl.last_hi)));
    }
    if let Some((start, last_hi)) = indented.take() {
        ranges.push(LiteralRange::new(start, trim_cr(ch, last_hi)));
    }
    ranges.sort_by_key(|r| r.start);
    (ranges, barriers, regions)
}

/// End of a native `$`/`$$` span starting at `i` (exclusive), using only
/// block barriers — the inline scan's view of math precedence: inside a
/// recognized native span, backticks do not open code (the mdast math
/// node owns them; TS `nativeLiteralRanges` never reports them).
fn native_math_end(ch: &[char], i: usize, barrier: usize) -> Option<usize> {
    let size = run_len(ch, i, '$');
    let eol = find_char(ch, i + size, '\n');
    let before_lo = line_start(ch, i);
    let before = &ch[before_lo..i];
    let line_rest = &ch[i + size..eol.unwrap_or(ch.len())];
    let display = size >= 2
        && before.len() <= 3
        && before.iter().all(|&c| c == ' ' || c == '\t')
        && !line_rest.contains(&'$');
    if display {
        let mut start = eol?;
        loop {
            if start >= ch.len() {
                return None;
            }
            start += 1;
            let next = find_char(ch, start, '\n');
            let line_end = next.unwrap_or(ch.len());
            // /^([ \t]{0,3})(\$+)[ \t]*\r?$/
            let mut k = start;
            let mut indent = 0;
            while k < line_end && indent < 3 && (ch[k] == ' ' || ch[k] == '\t') {
                k += 1;
                indent += 1;
            }
            let run_start = k;
            let n = run_len(ch, k, '$');
            if n >= size {
                let mut p = run_start + n;
                while p < line_end && (ch[p] == ' ' || ch[p] == '\t') {
                    p += 1;
                }
                if p == line_end || (p + 1 == line_end && ch[p] == '\r') {
                    if run_start >= barrier {
                        return None;
                    }
                    return Some(run_start + n);
                }
            }
            start = next?;
        }
    } else {
        let mut j = i + size;
        while j < ch.len() {
            if j >= barrier || blank_line_at(ch, j) {
                return None;
            }
            if ch[j] == '$' && !escaped_at(ch, j) {
                let n = run_len(ch, j, '$');
                if n == size {
                    return Some(j + n);
                }
                j += n;
            } else {
                j += 1;
            }
        }
        None
    }
}

/// Inline code spans outside block ranges, honoring native-math
/// precedence and paragraph boundaries (blank lines, interrupting block
/// starts). A closing run preceded by a backslash still closes, as in
/// the oracle grammar.
fn inline_code_ranges(
    ch: &[char],
    block: &[LiteralRange],
    barriers: &[usize],
    regions: &[LiteralRange],
) -> Vec<LiteralRange> {
    // Block code ranges and mathFlow regions are both opaque to the
    // inline scan (jump targets and closing-run barriers).
    let mut opaque: Vec<LiteralRange> = block.to_vec();
    opaque.extend(regions.iter().copied());
    opaque.sort_by_key(|r| r.start);
    let mut out = Vec::new();
    let next_block_start = |from: usize| -> usize {
        opaque
            .iter()
            .filter(|r| r.start > from)
            .map(|r| r.start)
            .min()
            .unwrap_or(ch.len())
    };
    let in_block = |i: usize| opaque.iter().any(|r| i >= r.start && i < r.end);

    let mut i = 0;
    while i < ch.len() {
        if in_block(i) {
            i = opaque
                .iter()
                .filter(|r| i >= r.start && i < r.end)
                .map(|r| r.end)
                .max()
                .unwrap_or(i + 1);
            continue;
        }
        match ch[i] {
            '`' if !escaped_at(ch, i) => {
                let n = run_len(ch, i, '`');
                let barrier = next_block_start(i).min(
                    barriers
                        .iter()
                        .copied()
                        .filter(|&b| b > i)
                        .min()
                        .unwrap_or(usize::MAX),
                );
                let mut j = i + n;
                let mut found = None;
                while j < ch.len() && j < barrier && !blank_line_at(ch, j) {
                    if ch[j] == '`' {
                        let m = run_len(ch, j, '`');
                        if m == n {
                            found = Some(j);
                            break;
                        }
                        j += m;
                    } else {
                        j += 1;
                    }
                }
                match found {
                    Some(close) => {
                        out.push(LiteralRange::new(i, close + n));
                        i = close + n;
                    }
                    None => i += n,
                }
            }
            '$' if !escaped_at(ch, i) => {
                let barrier = next_block_start(i).min(
                    barriers
                        .iter()
                        .copied()
                        .filter(|&b| b > i)
                        .min()
                        .unwrap_or(usize::MAX),
                );
                match native_math_end(ch, i, barrier) {
                    Some(end) => i = end,
                    // A failed math opener is consumed as literal text
                    // (the whole run), as in the oracle tokenizer.
                    None => i += run_len(ch, i, '$'),
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Port of `nativeLiteralRanges` (`content-reader.ts:79`): literal code
/// ranges from the hand-rolled CommonMark+math scan (see module docs for
/// the mdast substitution), offset-adjusted.
fn native_literal_ranges(ch: &[char], offset: usize) -> Vec<LiteralRange> {
    let (mut ranges, barriers, regions) = block_code_ranges(ch);
    ranges.extend(inline_code_ranges(ch, &ranges, &barriers, &regions));
    for r in &mut ranges {
        r.start += offset;
        r.end += offset;
    }
    ranges.sort_by_key(|r| r.start);
    ranges
}

/// Port of `escapedFenceRanges` (`content-reader.ts:24`): virtual lines
/// split on literal `\n`/`\r\n` sequences protect standalone encoded
/// fences from the generic layout decoder.
fn escaped_fence_ranges(
    text: &[char],
    mut native: Vec<LiteralRange>,
) -> (Vec<LiteralRange>, Vec<LiteralRange>) {
    let has_literal_n = text.windows(2).any(|w| w == ['\\', 'n']);
    let has_fence_run = {
        let mut run = 0usize;
        let mut found = false;
        let mut prev = '\0';
        for &c in text {
            if c == prev && (c == '`' || c == '~') {
                run += 1;
            } else {
                run = 1;
            }
            prev = c;
            if run >= 3 {
                found = true;
                break;
            }
        }
        found
    };
    if !has_literal_n || !has_fence_run {
        return (Vec::new(), native);
    }

    // Virtual lines via /\r\n?|\n|(\\+)(r\\n|n)?/g (global, leftmost).
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        if text[i] == '\r' {
            let mlen = if text.get(i + 1) == Some(&'\n') { 2 } else { 1 };
            lines.push((start, i));
            start = i + mlen;
            i += mlen;
            continue;
        }
        if text[i] == '\n' {
            lines.push((start, i));
            start = i + 1;
            i += 1;
            continue;
        }
        if text[i] == '\\' {
            let run_start = i;
            let runlen = run_len(text, i, '\\');
            let after = run_start + runlen;
            // (r\\n|n): "r\n" (3 chars) tried before "n".
            let group_len = if text.get(after) == Some(&'r')
                && text.get(after + 1) == Some(&'\\')
                && text.get(after + 2) == Some(&'n')
            {
                3
            } else if text.get(after) == Some(&'n') {
                1
            } else {
                0
            };
            if group_len > 0 && runlen % 2 == 1 {
                let boundary = run_start + runlen - 1;
                lines.push((start, boundary));
                start = after + group_len;
                i = start;
            } else {
                i = after + group_len;
            }
            continue;
        }
        i += 1;
    }
    lines.push((start, text.len()));

    let mut fences: Vec<LiteralRange> = Vec::new();
    let mut opening: Option<(usize, char, usize)> = None; // (start, fence char, len)

    let protect = |start: usize,
                   end: usize,
                   complete: bool,
                   native: &mut Vec<LiteralRange>,
                   fences: &mut Vec<LiteralRange>| {
        let mut fence_start = start;
        let probe_end = (start + 3).min(text.len());
        while fence_start < probe_end && text[fence_start] == ' ' {
            fence_start += 1;
        }
        let overlapped = native
            .iter()
            .any(|l| l.start <= fence_start && l.end > start && (l.start < start || l.end > end));
        if !overlapped {
            fences.push(LiteralRange {
                start,
                end,
                escaped_fence: complete,
            });
            if native
                .iter()
                .any(|l| l.start >= start && l.start < end && l.end > end)
            {
                let suffix = native_literal_ranges(&text[end..], end);
                let kept: Vec<LiteralRange> =
                    native.iter().filter(|l| l.start < start).copied().collect();
                *native = kept;
                native.extend(suffix);
            }
        }
    };

    for &(line_lo, line_hi) in &lines {
        let value = &text[line_lo..line_hi];
        if opening.is_none() {
            // /^[ ]{0,3}(`{3,}|~{3,})(.*)$/
            let mut k = 0;
            while k < value.len() && k < 3 && value[k] == ' ' {
                k += 1;
            }
            if k >= value.len() || (value[k] != '`' && value[k] != '~') {
                continue;
            }
            let fc = value[k];
            let n = run_len(value, k, fc);
            if n < 3 {
                continue;
            }
            if fc == '`' && value[k + n..].contains(&'`') {
                continue;
            }
            if native.iter().any(|r| r.start < line_lo && r.end > line_lo) {
                continue;
            }
            opening = Some((line_lo, fc, n));
            continue;
        }
        let (open_start, open_char, open_len) = opening.unwrap();
        // /^[ ]{0,3}(`{3,}|~{3,})[ \t]*$/
        let mut k = 0;
        while k < value.len() && k < 3 && value[k] == ' ' {
            k += 1;
        }
        let mut close: Option<(char, usize)> = None;
        if k < value.len() && (value[k] == '`' || value[k] == '~') {
            let cc = value[k];
            let n = run_len(value, k, cc);
            let mut p = k + n;
            while p < value.len() && (value[p] == ' ' || value[p] == '\t') {
                p += 1;
            }
            if p == value.len() {
                close = Some((cc, n));
            }
        }
        match close {
            Some((cc, n)) if cc == open_char && n >= open_len => {
                protect(open_start, line_hi, true, &mut native, &mut fences);
                opening = None;
            }
            _ => {}
        }
    }
    if let Some((open_start, _, _)) = opening {
        protect(open_start, text.len(), false, &mut native, &mut fences);
    }
    (fences, native)
}

/// Port of `literalRanges` (`content-reader.ts:92`).
fn literal_ranges(text: &[char]) -> Vec<LiteralRange> {
    let native = native_literal_ranges(text, 0);
    let (fences, native) = escaped_fence_ranges(text, native);
    let mut out: Vec<LiteralRange> = native
        .iter()
        .filter(|r| !fences.iter().any(|f| f.start <= r.start && r.start < f.end))
        .copied()
        .collect();
    out.extend(fences);
    out.sort_by_key(|r| r.start);
    out
}

// ------------------------------------------------------------ span reader

/// Port of `readContentSpans` (`content-reader.ts:102`).
pub fn read_content_spans(text: &str) -> Vec<ContentSpan> {
    let ch = to_chars(text);
    let literals = literal_ranges(&ch);
    let mut spans: Vec<ContentSpan> = Vec::new();
    let mut literal = 0usize;
    let mut i = 0usize;
    let mut plain = 0usize;
    let len = ch.len();

    while i < len {
        while literal < literals.len() && literals[literal].end <= i {
            literal += 1;
        }
        let barrier = literals.get(literal).map(|r| r.start).unwrap_or(usize::MAX);
        if i >= barrier {
            let lit = literals[literal];
            if plain < i {
                spans.push(ContentSpan::Prose {
                    raw: slice_str(&ch, plain, i),
                });
            }
            spans.push(ContentSpan::Code {
                raw: slice_str(&ch, i, lit.end),
                escaped_fence: lit.escaped_fence,
            });
            i = lit.end;
            plain = lit.end;
            continue;
        }

        let mut open_len = 0usize;
        let mut close_len = 0usize;
        let mut display = false;
        let mut after: Option<usize> = None;
        let mut at: Option<usize> = None;
        let mut open_s = String::new();
        let mut close_s = String::new();

        if ch[i] == '\\' && !escaped_at(&ch, i) && matches!(ch.get(i + 1), Some('(') | Some('[')) {
            open_s = slice_str(&ch, i, i + 2);
            close_s = if open_s == "\\(" {
                "\\)".into()
            } else {
                "\\]".into()
            };
            display = open_s == "\\[";
            open_len = 2;
            let close_chars: Vec<char> = close_s.chars().collect();
            let mut j = i + 2;
            while j + 1 < len {
                if j >= barrier || (!display && blank_line_at(&ch, j)) {
                    break;
                }
                if starts_with_at(&ch, j, &close_chars) && !escaped_at(&ch, j) {
                    at = Some(j);
                    after = Some(j + 2);
                    break;
                }
                j += 1;
            }
        } else if ch[i] == '$' && !escaped_at(&ch, i) {
            let size = run_len(&ch, i, '$');
            open_s = "$".repeat(size);
            open_len = size;
            let eol = find_char(&ch, i + size, '\n');
            let before_lo = line_start(&ch, i);
            let before = &ch[before_lo..i];
            let line_rest_end = eol.unwrap_or(len);
            display = size >= 2
                && before.len() <= 3
                && before.iter().all(|&c| c == ' ' || c == '\t')
                && !ch[i + size..line_rest_end].contains(&'$');
            if display {
                let mut start = match eol {
                    Some(e) => e,
                    None => usize::MAX,
                };
                while start < len {
                    start += 1;
                    if start > len {
                        break;
                    }
                    let next = find_char(&ch, start, '\n');
                    let line_end = next.unwrap_or(len);
                    // /^([ \t]{0,3})(\$+)[ \t]*\r?$/
                    let mut k = start;
                    let mut indent = 0;
                    while k < line_end && indent < 3 && (ch[k] == ' ' || ch[k] == '\t') {
                        k += 1;
                        indent += 1;
                    }
                    let n = run_len(&ch, k, '$');
                    if n >= size {
                        let mut p = k + n;
                        while p < line_end && (ch[p] == ' ' || ch[p] == '\t') {
                            p += 1;
                        }
                        if p == line_end || (p + 1 == line_end && ch[p] == '\r') {
                            at = Some(k);
                            close_len = n;
                            close_s = slice_str(&ch, k, k + n);
                            after = Some(k + n);
                            break;
                        }
                    }
                    match next {
                        Some(nx) => start = nx,
                        None => break,
                    }
                }
            } else {
                let mut j = i + size;
                while j < len {
                    if j >= barrier || blank_line_at(&ch, j) {
                        break;
                    }
                    if ch[j] == '$' && !escaped_at(&ch, j) {
                        let n = run_len(&ch, j, '$');
                        if n == size {
                            at = Some(j);
                            close_len = n;
                            close_s = open_s.clone();
                            after = Some(j + n);
                            break;
                        }
                        j += n;
                    } else {
                        j += 1;
                    }
                }
            }
        }

        if let (Some(at_pos), Some(after_pos)) = (at, after) {
            if plain < i {
                spans.push(ContentSpan::Prose {
                    raw: slice_str(&ch, plain, i),
                });
            }
            let _ = close_len;
            spans.push(ContentSpan::Math {
                raw: slice_str(&ch, i, after_pos),
                body: slice_str(&ch, i + open_len, at_pos),
                open: open_s,
                close: close_s,
                display,
            });
            i = after_pos;
            plain = after_pos;
        } else {
            i += if open_len > 0 { open_len } else { 1 };
        }
    }
    if plain < len {
        spans.push(ContentSpan::Prose {
            raw: slice_str(&ch, plain, len),
        });
    }
    spans
}

/// Port of `mapMathContent` (`content-reader.ts:156`).
pub fn map_math_content(text: &str, transform: impl Fn(&str, bool) -> String) -> String {
    let mut out = String::new();
    for span in read_content_spans(text) {
        match span {
            ContentSpan::Math {
                open,
                body,
                close,
                display,
                ..
            } => {
                out.push_str(&open);
                out.push_str(&transform(&body, display));
                out.push_str(&close);
            }
            other => out.push_str(other.raw()),
        }
    }
    out
}

// --------------------------------------------------------------- TeX ranges

/// `TexRange` (`content-reader.ts:178`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TexRangeKind {
    Row,
    Encoded,
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexRange {
    pub start: usize,
    pub end: usize,
    pub kind: TexRangeKind,
    pub factor: Option<usize>,
}

/// Port of `numericPercentEscape` (`content-reader.ts:179`). `percent`
/// is a char index (TS: UTF-16 unit index; see module docs).
pub fn numeric_percent_escape(inner: &str, percent: usize) -> bool {
    numeric_percent_escape_chars(&to_chars(inner), percent)
}

pub(crate) fn numeric_percent_escape_chars(inner: &[char], percent: usize) -> bool {
    let mut start = percent.min(inner.len());
    while start > 0 && inner[start - 1] == '\\' {
        start -= 1;
    }
    let run = percent - start.min(percent);
    if run < 2 || !run.is_multiple_of(2) {
        return false;
    }
    // /\d[ \t]*$/ on inner[..start]
    let mut e = start;
    while e > 0 && (inner[e - 1] == ' ' || inner[e - 1] == '\t') {
        e -= 1;
    }
    if e == 0 || !inner[e - 1].is_ascii_digit() {
        return false;
    }
    let tail = &inner[(percent + 1).min(inner.len())..];
    // /^[\s.)\]}]*$/
    if tail
        .iter()
        .all(|&c| js_is_space(c) || matches!(c, '.' | ')' | ']' | '}'))
    {
        return true;
    }
    // !/[\r\n]/ && !/^[ \t]*[A-Za-z]/
    !tail.iter().any(|&c| c == '\r' || c == '\n')
        && !{
            let mut k = 0;
            while k < tail.len() && (tail[k] == ' ' || tail[k] == '\t') {
                k += 1;
            }
            k < tail.len() && tail[k].is_ascii_alphabetic()
        }
}

/// Marker `^(begin|end)\s*\{([^{}]+)\}` at `pos`: (is_begin, name, len).
fn env_marker(ch: &[char], pos: usize) -> Option<(bool, String, usize)> {
    let rest = &ch[pos.min(ch.len())..];
    let (is_begin, kw_len) = if starts_with_at(rest, 0, &['b', 'e', 'g', 'i', 'n']) {
        (true, 5)
    } else if starts_with_at(rest, 0, &['e', 'n', 'd']) {
        (false, 3)
    } else {
        return None;
    };
    let mut k = kw_len;
    while k < rest.len() && js_is_space(rest[k]) {
        k += 1;
    }
    if rest.get(k) != Some(&'{') {
        return None;
    }
    k += 1;
    let name_start = k;
    while k < rest.len() && rest[k] != '{' && rest[k] != '}' {
        k += 1;
    }
    if k >= rest.len() || rest[k] != '}' || k == name_start {
        return None;
    }
    Some((is_begin, rest[name_start..k].iter().collect(), k + 1))
}

/// Port of `texRanges` (`content-reader.ts:192`).
pub fn tex_ranges(inner: &str) -> Vec<TexRange> {
    tex_ranges_chars(&to_chars(inner))
}

pub(crate) fn tex_ranges_chars(inner: &[char]) -> Vec<TexRange> {
    let mut ranges: Vec<TexRange> = Vec::new();
    let mut stack: Vec<(String, usize, usize)> = Vec::new(); // (name, start, factor)
    let mut i = 0usize;
    while i < inner.len() {
        if inner[i] == '%' && !escaped_at(inner, i) {
            let mut start = i;
            while start > 0 && inner[start - 1] == '\\' {
                start -= 1;
            }
            let factor = stack.last().map(|f| f.2).or_else(|| {
                ranges
                    .iter()
                    .rev()
                    .find(|r| r.kind == TexRangeKind::Encoded && i >= r.start && i < r.end)
                    .and_then(|r| r.factor)
            });
            let encoded_literal = factor.is_some_and(|f| {
                f > 1 && (i - start).is_multiple_of(f) && !((i - start) / f).is_multiple_of(2)
            });
            let native = stack.iter().any(|f| f.2 == 1)
                || ranges
                    .iter()
                    .any(|r| r.kind == TexRangeKind::Row && i >= r.start && i < r.end);
            if encoded_literal || (!native && numeric_percent_escape_chars(inner, i)) {
                i += 1;
                continue;
            }
            let newline = find_char(inner, i, '\n');
            let end = newline.map(|n| n + 1).unwrap_or(inner.len());
            ranges.push(TexRange {
                start: i,
                end,
                kind: TexRangeKind::Comment,
                factor: None,
            });
            i = end;
            continue;
        }
        if inner[i] != '\\' {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < inner.len() && inner[end] == '\\' {
            end += 1;
        }
        let count = end - i;
        if let Some((is_begin, name, mlen)) = env_marker(inner, end) {
            let factor = if count % 2 == 1 { 1 } else { count };
            if is_begin {
                stack.push((name, i, factor));
            } else if let Some((_, open_start, _)) = stack.pop_if(|f| f.0 == name && f.2 == factor)
            {
                ranges.push(TexRange {
                    start: open_start,
                    end: end + mlen,
                    kind: if factor == 1 {
                        TexRangeKind::Row
                    } else {
                        TexRangeKind::Encoded
                    },
                    factor: Some(factor),
                });
            }
            i = end + mlen;
            continue;
        }
        // \substack{...} — KaTeX expands its argument into subarray, so
        // these are row separators even without literal begin/end.
        if starts_with_at(inner, end, &['s', 'u', 'b', 's', 't', 'a', 'c', 'k']) {
            let mut k = end + 8;
            while k < inner.len() && js_is_space(inner[k]) {
                k += 1;
            }
            if inner.get(k) == Some(&'{') {
                let mut depth = 1i32;
                let mut j = k + 1;
                while j < inner.len() && depth > 0 {
                    if inner[j] == '%' && !escaped_at(inner, j) {
                        match find_char(inner, j, '\n') {
                            Some(lf) => {
                                j = lf;
                            }
                            None => {
                                j = inner.len();
                            }
                        }
                        // TS `continue` inside a `for(;;j++)` also bumps j.
                        j += 1;
                        continue;
                    }
                    if !escaped_at(inner, j) {
                        if inner[j] == '{' {
                            depth += 1;
                        } else if inner[j] == '}' {
                            depth -= 1;
                        }
                    }
                    j += 1;
                }
                if depth == 0 {
                    let factor = if count % 2 == 1 { 1 } else { count };
                    ranges.push(TexRange {
                        start: i,
                        end: j,
                        kind: if factor == 1 {
                            TexRangeKind::Row
                        } else {
                            TexRangeKind::Encoded
                        },
                        factor: Some(factor),
                    });
                }
            }
        }
        i = end;
    }
    ranges.sort_by_key(|r| r.start);
    ranges
}

/// Port of `outsideTexComments` (`content-reader.ts:236`).
pub fn outside_tex_comments(body: &str, transform: impl Fn(&str) -> String) -> String {
    outside_tex_comments_chars(body, transform)
}

pub(crate) fn outside_tex_comments_chars(body: &str, transform: impl Fn(&str) -> String) -> String {
    let ch = to_chars(body);
    let mut from = 0usize;
    let mut out = String::new();
    for range in tex_ranges_chars(&ch)
        .into_iter()
        .filter(|r| r.kind == TexRangeKind::Comment)
    {
        out.push_str(&transform(&slice_str(&ch, from, range.start)));
        out.push_str(&slice_str(&ch, range.start, range.end));
        from = range.end;
    }
    out.push_str(&transform(&slice_str(&ch, from, ch.len())));
    out
}

// ------------------------------------------------------- TeX parseability

const TWO_ARG_COMMANDS: &[&str] = &[
    "frac",
    "dfrac",
    "tbinom",
    "binom",
    "dbinom",
    "overset",
    "underset",
    "stackrel",
    "sfrac",
    "prescript",
];
const THREE_ARG_COMMANDS: &[&str] = &["prescript"];
const ONE_ARG_COMMANDS: &[&str] = &[
    "sqrt",
    "hat",
    "bar",
    "vec",
    "tilde",
    "widehat",
    "widetilde",
    "dot",
    "ddot",
    "acute",
    "grave",
    "breve",
    "check",
    "mathring",
    "text",
    "textrm",
    "textbf",
    "textit",
    "textsf",
    "texttt",
    "mathrm",
    "mathbf",
    "mathit",
    "mathcal",
    "mathbb",
    "mathfrak",
    "mathsf",
    "mathtt",
    "boldsymbol",
    "bm",
    "boxed",
    "displaystyle",
    "textstyle",
    "limits",
];

/// Lookahead: consume one TeX argument (group or single token) starting
/// at or after `pos` (skipping spaces). Returns the index just past it,
/// or `None` when no argument is present.
fn consume_one_arg(ch: &[char], mut pos: usize) -> Option<usize> {
    while pos < ch.len() && js_is_space(ch[pos]) {
        pos += 1;
    }
    if pos >= ch.len() || ch[pos] == '}' {
        return None;
    }
    if ch[pos] == '{' {
        let mut depth = 0i32;
        let mut k = pos;
        while k < ch.len() {
            if !escaped_at(ch, k) {
                if ch[k] == '{' {
                    depth += 1;
                } else if ch[k] == '}' {
                    depth -= 1;
                    if depth == 0 {
                        return Some(k + 1);
                    }
                }
            }
            k += 1;
        }
        return None;
    }
    if ch[pos] == '\\' {
        let mut k = pos;
        while k < ch.len() && ch[k] == '\\' {
            k += 1;
        }
        if k < ch.len() && ch[k].is_ascii_alphabetic() {
            while k < ch.len() && ch[k].is_ascii_alphabetic() {
                k += 1;
            }
            return Some(k);
        }
        return Some((k + 1).min(ch.len()));
    }
    Some(pos + 1)
}

/// Macros defined inside the body (`\newcommand{\foo}`, `\def\foo`, …)
/// count as known for this body, as they would for KaTeX.
fn body_defined_macros(ch: &[char]) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '\\' {
            for name in [
                "newcommand",
                "renewcommand",
                "providecommand",
                "def",
                "gdef",
                "edef",
            ] {
                let nch: Vec<char> = name.chars().collect();
                if starts_with_at(ch, i + 1, &nch) {
                    let mut k = i + 1 + nch.len();
                    if name != "def" && name != "gdef" && name != "edef" && ch.get(k) == Some(&'*')
                    {
                        k += 1;
                    }
                    while k < ch.len() && js_is_space(ch[k]) {
                        k += 1;
                    }
                    if matches!(name, "newcommand" | "renewcommand" | "providecommand")
                        && ch.get(k) == Some(&'{')
                    {
                        k += 1;
                        while k < ch.len() && js_is_space(ch[k]) {
                            k += 1;
                        }
                    }
                    if ch.get(k) == Some(&'\\') {
                        k += 1;
                        let s = k;
                        while k < ch.len() && ch[k].is_ascii_alphabetic() {
                            k += 1;
                        }
                        if k > s {
                            out.insert(ch[s..k].iter().collect());
                        }
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    out
}

/// Structural stand-in for KaTeX `canParseTex` (`content-reader.ts:173`),
/// used only by the heal guard in `math_delims`: balanced braces,
/// matched `\begin`/`\end`, known commands only, required arguments for
/// the common fixed-arity commands present, no dangling `^`/`_`, matched
/// `\left`/`\right`, `\verb` bodies skipped. Unlike KaTeX it cannot see
/// semantic errors (bad delimiters, invalid environment contents); such
/// inputs can only make the guard more permissive, never less.
pub fn can_parse_tex(body: &str, display: bool) -> bool {
    can_parse_tex_chars(&to_chars(body), display)
}

pub(crate) fn can_parse_tex_chars(ch: &[char], _display: bool) -> bool {
    let defined = body_defined_macros(ch);
    let mut depth = 0i32;
    let mut envs: Vec<String> = Vec::new();
    let mut left_right = 0i32;
    let mut i = 0usize;
    while i < ch.len() {
        match ch[i] {
            '%' => match find_char(ch, i, '\n') {
                Some(lf) => i = lf + 1,
                None => i = ch.len(),
            },
            '{' => {
                depth += 1;
                i += 1;
            }
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                i += 1;
            }
            '^' | '_' => {
                let mut k = i + 1;
                while k < ch.len() && js_is_space(ch[k]) {
                    k += 1;
                }
                if k >= ch.len() || ch[k] == '}' {
                    return false;
                }
                i += 1;
            }
            '\\' => {
                let mut k = i;
                while k < ch.len() && ch[k] == '\\' {
                    k += 1;
                }
                let run = k - i;
                if run.is_multiple_of(2) {
                    // Row breaks only; following letters are literal text.
                    i = k;
                    continue;
                }
                if k >= ch.len() {
                    // Trailing single backslash: KaTeX errors.
                    return false;
                }
                if ch[k].is_ascii_alphabetic() {
                    let s = k;
                    while k < ch.len() && ch[k].is_ascii_alphabetic() {
                        k += 1;
                    }
                    let name: String = ch[s..k].iter().collect();
                    if name == "verb" || name == "verb*" {
                        // skip to matching delimiter
                        if k < ch.len() {
                            let delim = ch[k];
                            k += 1;
                            while k < ch.len() && ch[k] != delim {
                                k += 1;
                            }
                            if k < ch.len() {
                                k += 1;
                            }
                        }
                        i = k;
                        continue;
                    }
                    if name == "begin" || name == "end" {
                        let mut p = k;
                        while p < ch.len() && js_is_space(ch[p]) {
                            p += 1;
                        }
                        if ch.get(p) != Some(&'{') {
                            return false;
                        }
                        let ns = p + 1;
                        let mut e = ns;
                        while e < ch.len() && ch[e] != '}' && ch[e] != '{' {
                            e += 1;
                        }
                        if e >= ch.len() || ch[e] != '}' {
                            return false;
                        }
                        let env: String = ch[ns..e].iter().collect();
                        if name == "begin" {
                            envs.push(env);
                        } else if envs.last() == Some(&env) {
                            envs.pop();
                        } else {
                            return false;
                        }
                        i = e + 1;
                        continue;
                    }
                    if !known_tex_command(&name) && !defined.contains(&name) {
                        return false;
                    }
                    if name == "left" {
                        left_right += 1;
                    } else if name == "right" {
                        left_right -= 1;
                        if left_right < 0 {
                            return false;
                        }
                    }
                    let mut pos = k;
                    let need = if THREE_ARG_COMMANDS.contains(&name.as_str()) {
                        3
                    } else if TWO_ARG_COMMANDS.contains(&name.as_str()) {
                        2
                    } else if ONE_ARG_COMMANDS.contains(&name.as_str())
                        && !matches!(name.as_str(), "displaystyle" | "textstyle" | "limits")
                    {
                        1
                    } else {
                        0
                    };
                    for _ in 0..need {
                        match consume_one_arg(ch, pos) {
                            Some(next) => pos = next,
                            None => return false,
                        }
                    }
                    i = k;
                } else {
                    // Single-char command (\{, \%, \\, \,, ...): consume it.
                    i = k + 1;
                }
            }
            _ => i += 1,
        }
    }
    depth == 0 && envs.is_empty() && left_right == 0
}

// ------------------------------------------------- document layout decode

/// `decodeEscapedCodeFence` (`content-reader.ts:248`): one JSON-string
/// layer over a standalone fence, validated as a single code block.
/// Divergence: serde_json rejects lone-surrogate escapes that JS
/// `JSON.parse` accepts; such raws cannot arise from a Rust `String`.
fn decode_escaped_code_fence(raw: &str) -> Option<String> {
    if raw.contains('\r') || raw.contains('\n') {
        return None;
    }
    let decoded: String = serde_json::from_str(&format!("\"{raw}\"")).ok()?;
    let dch: Vec<char> = decoded.chars().collect();
    // split(/\r?\n/)
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut lo = 0usize;
    let mut i = 0usize;
    while i < dch.len() {
        if dch[i] == '\n' {
            let hi = if i > lo && dch[i - 1] == '\r' {
                i - 1
            } else {
                i
            };
            lines.push((lo, hi));
            lo = i + 1;
        }
        i += 1;
    }
    lines.push((lo, dch.len()));
    if lines.len() < 2 {
        return None;
    }
    let fence_run_at = |line: &(usize, usize), closing: bool| -> Option<(char, usize)> {
        let (l, h) = *line;
        let slice = &dch[l..h];
        let mut k = 0;
        while k < slice.len() && k < 3 && slice[k] == ' ' {
            k += 1;
        }
        if k >= slice.len() || (slice[k] != '`' && slice[k] != '~') {
            return None;
        }
        let fc = slice[k];
        let n = run_len(slice, k, fc);
        if n < 3 {
            return None;
        }
        if closing {
            let mut p = k + n;
            while p < slice.len() && (slice[p] == ' ' || slice[p] == '\t') {
                p += 1;
            }
            if p != slice.len() {
                return None;
            }
        } else if fc == '`' && slice[k + n..].contains(&'`') {
            return None;
        }
        Some((fc, n))
    };
    let (open_char, open_len) = fence_run_at(&lines[0], false)?;
    let (close_char, close_len) = fence_run_at(lines.last().unwrap(), true)?;
    if close_char != open_char || close_len < open_len {
        return None;
    }
    // Reject early closes (extra blocks after the first fence).
    for line in &lines[1..lines.len() - 1] {
        if let Some((cc, n)) = fence_run_at(line, true) {
            if cc == open_char && n >= open_len {
                return None;
            }
        }
    }
    Some(decoded)
}

/// `\n[A-Za-z]*` token after a backslash run (`(\\+)(n[A-Za-z]*)`):
/// (run_start, run_len, name_start, name_end).
fn n_tokens(ch: &[char]) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '\\' {
            let run_start = i;
            let runlen = run_len(ch, i, '\\');
            let after = run_start + runlen;
            if ch.get(after) == Some(&'n') {
                let mut e = after + 1;
                while e < ch.len() && ch[e].is_ascii_alphabetic() {
                    e += 1;
                }
                out.push((run_start, runlen, after, e));
                i = e;
            } else {
                i = after;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// `\` + word(s), optional `*`, spaces, optional `{`+spaces, then
/// `\` + `n[A-Za-z]+` (for `newcommand` family) or `\`+capture (for
/// `def` family, no brace). Mirrors the two global regexes at
/// `content-reader.ts:268`.
fn declared_n_commands(candidates: &[char]) -> HashSet<String> {
    let mut out = HashSet::new();
    let brace_families: [&[&str]; 2] = [
        &["newcommand", "renewcommand", "providecommand"],
        &["def", "gdef", "edef"],
    ];
    for (fi, names) in brace_families.iter().enumerate() {
        let with_brace = fi == 0;
        let mut i = 0;
        while i < candidates.len() {
            if candidates[i] == '\\' {
                let mut matched_any = false;
                for name in names.iter() {
                    let nch: Vec<char> = name.chars().collect();
                    if !starts_with_at(candidates, i + 1, &nch) {
                        continue;
                    }
                    matched_any = true;
                    let mut k = i + 1 + nch.len();
                    if with_brace && candidates.get(k) == Some(&'*') {
                        k += 1;
                    }
                    while k < candidates.len() && js_is_space(candidates[k]) {
                        k += 1;
                    }
                    if with_brace && candidates.get(k) == Some(&'{') {
                        k += 1;
                        while k < candidates.len() && js_is_space(candidates[k]) {
                            k += 1;
                        }
                    }
                    if candidates.get(k) == Some(&'\\') && candidates.get(k + 1) == Some(&'n') {
                        let s = k + 1;
                        let mut e = s + 1;
                        while e < candidates.len() && candidates[e].is_ascii_alphabetic() {
                            e += 1;
                        }
                        if e > s + 1 {
                            out.insert(candidates[s..e].iter().collect());
                        }
                    }
                    break;
                }
                let _ = matched_any;
            }
            i += 1;
        }
    }
    out
}

/// Port of `recoverDocumentLayout` (`content-reader.ts:265`).
pub fn recover_document_layout(text: &str) -> String {
    let spans = read_content_spans(text);
    let mut cand_chars: Vec<char> = Vec::new();
    for span in spans.iter().filter(|s| !s.is_code()) {
        if !cand_chars.is_empty() {
            cand_chars.push('\0');
        }
        cand_chars.extend(span.raw().chars());
    }
    // TS joins only the non-code raws with \u0000 (no trailing separator
    // effect on the regexes below other than a boundary char).
    let declared = declared_n_commands(&cand_chars);
    let known_n = |name: &str| declared.contains(name) || known_tex_command(name);

    let tokens = n_tokens(&cand_chars);
    let evidence = tokens
        .iter()
        .filter(|&&(_, runlen, ns, ne)| {
            runlen % 2 == 1 && !known_n(&slice_str(&cand_chars, ns, ne))
        })
        .count();
    let has_even_known = {
        // /(\\+)([A-Za-z]+)/g over candidates
        let mut found = false;
        let mut i = 0;
        while i < cand_chars.len() && !found {
            if cand_chars[i] == '\\' {
                let runlen = run_len(&cand_chars, i, '\\');
                let after = i + runlen;
                let mut e = after;
                while e < cand_chars.len() && cand_chars[e].is_ascii_alphabetic() {
                    e += 1;
                }
                if e > after
                    && runlen.is_multiple_of(2)
                    && known_tex_command(&slice_str(&cand_chars, after, e))
                {
                    found = true;
                }
                i = if e > after { e } else { after };
            } else {
                i += 1;
            }
        }
        found
    };
    let has_literal_nn = cand_chars.windows(4).any(|w| w == ['\\', 'n', '\\', 'n']);

    let mut recovered_fences: Vec<(usize, String)> = Vec::new();
    for (idx, span) in spans.iter().enumerate() {
        if let ContentSpan::Code {
            raw,
            escaped_fence: true,
        } = span
        {
            if let Some(decoded) = decode_escaped_code_fence(raw) {
                recovered_fences.push((idx, decoded));
            }
        }
    }
    let has_escaped_fence = !recovered_fences.is_empty();
    let structural =
        has_escaped_fence || evidence >= 2 || has_literal_nn || (evidence > 0 && has_even_known);
    if !structural {
        return text.to_string();
    }

    let decode = |part: &str| -> String {
        let pch = to_chars(part);
        let toks = n_tokens(&pch);
        let mut out = String::new();
        let mut last = 0usize;
        for (run_start, runlen, ns, ne) in toks {
            if runlen % 2 == 0 {
                continue;
            }
            let name = slice_str(&pch, ns, ne);
            if known_n(&name) {
                continue;
            }
            // word = part[..run_start].split(/\s/).at(-1)
            let mut word_start = 0usize;
            for (k, &c) in pch[..run_start].iter().enumerate() {
                if js_is_space(c) {
                    word_start = k + 1;
                }
            }
            let word = slice_str(&pch, word_start, run_start);
            let whole = slice_str(&pch, run_start, ne);
            let test = format!("{word}{whole}");
            let tb = test.as_bytes();
            let path_like = (test.len() > 3
                && tb.first().is_some_and(|b| b.is_ascii_alphabetic())
                && tb[1] == b':'
                && matches!(tb[2], b'\\' | b'/'))
                || test.starts_with("http://")
                || test.starts_with("https://")
                || test.starts_with('/');
            if path_like {
                continue;
            }
            out.push_str(&slice_str(&pch, last, run_start));
            for _ in 0..runlen - 1 {
                out.push('\\');
            }
            out.push('\n');
            out.push_str(&name[1..]);
            last = ne;
        }
        out.push_str(&slice_str(&pch, last, pch.len()));
        out
    };

    // projected bodies per span
    let bodies: Vec<String> = spans
        .iter()
        .enumerate()
        .map(|(idx, span)| match span {
            ContentSpan::Math { body, .. } => outside_tex_comments_chars(body, decode),
            ContentSpan::Code { raw, .. } => recovered_fences
                .iter()
                .find(|(i, _)| *i == idx)
                .map(|(_, d)| d.clone())
                .unwrap_or_else(|| raw.clone()),
            other => decode(other.raw()),
        })
        .collect();

    let line_prefix_blank = |s: &str| -> bool {
        let tail = match s.rfind('\n') {
            Some(pos) => &s[pos + 1..],
            None => s,
        };
        tail.chars().count() <= 3 && tail.chars().all(|c| c == ' ' || c == '\t')
    };

    let mut out = String::new();
    for (idx, span) in spans.iter().enumerate() {
        let body = &bodies[idx];
        if let ContentSpan::Code { raw, .. } = span {
            if body != raw {
                if !line_prefix_blank(&out) {
                    out.push_str("\n\n");
                }
                out.push_str(body);
                if let Some(next) = spans.get(idx + 1) {
                    let next_text = match next {
                        ContentSpan::Math { open, .. } => open.as_str(),
                        _ => bodies[idx + 1].as_str(),
                    };
                    if !next_text.starts_with('\n') && !next_text.starts_with('\r') {
                        out.push_str("\n\n");
                    }
                }
                continue;
            }
        }
        match span {
            ContentSpan::Math {
                open,
                body: orig_body,
                close,
                ..
            } => {
                // Decoding layout can expose a flow opener whose close
                // sits on the formula line: frame both ends.
                if open.chars().count() >= 2
                    && open.chars().all(|c| c == '$')
                    && body != orig_body
                    && body.contains('\n')
                {
                    if !line_prefix_blank(&out) {
                        out.push_str("\n\n");
                    }
                    out.push_str(open);
                    if !body.starts_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(body);
                    if !body.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(close);
                    if let Some(next) = spans.get(idx + 1) {
                        let next_text = match next {
                            ContentSpan::Math { open: o, .. } => o.as_str(),
                            _ => bodies[idx + 1].as_str(),
                        };
                        if !next_text.starts_with('\n') && !next_text.starts_with('\r') {
                            out.push_str("\n\n");
                        }
                    }
                } else {
                    out.push_str(open);
                    out.push_str(body);
                    out.push_str(close);
                }
            }
            _other => out.push_str(body),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Span shapes behind the container/code cases:
    // parity: learnharness/tests/content-recovery.test.ts:54 — spec 06 §2.10
    #[test]
    fn fence_ranges_start_at_the_fence_not_the_container() {
        let spans = read_content_spans("> ~~~text\n> $\\\\alpha$ \\n\\n\n> ~~~");
        assert_eq!(
            spans.iter().map(|s| s.raw()).collect::<Vec<_>>(),
            vec!["> ", "~~~text\n> $\\\\alpha$ \\n\\n\n> ~~~"]
        );
    }

    // parity: learnharness/tests/content-recovery.test.ts:84 — spec 06 §2.10
    #[test]
    fn math_cannot_consume_code_span_or_blank_paragraph() {
        let spans = read_content_spans("Price $5.\n\nThen $x$ and `code` remains.");
        let math_bodies: Vec<&str> = spans
            .iter()
            .filter_map(|s| match s {
                ContentSpan::Math { body, .. } => Some(body.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(math_bodies, vec!["x"]);
        assert!(spans.iter().any(|s| matches!(
            s,
            ContentSpan::Code { raw, .. } if raw == "`code`"
        )));
    }

    // parity: learnharness/tests/render-markdown.test.tsx:73 — spec 06 §2.10
    #[test]
    fn inline_code_is_a_barrier_not_math() {
        let spans = read_content_spans("run `\\(x\\)` locally");
        assert!(spans.iter().all(|s| !matches!(s, ContentSpan::Math { .. })));
    }

    // parity: learnharness/tests/render-streaming-math.test.tsx:96 — spec 06 §2.10
    #[test]
    fn native_math_owns_backticks() {
        let spans = read_content_spans("$a `x` y$ and $not `code` math$");
        let all_math = spans.iter().all(|s| {
            !matches!(
                s,
                ContentSpan::Code {
                    escaped_fence: false,
                    ..
                }
            )
        });
        assert!(all_math);
    }

    // mdast mathFlow (`content-reader.ts:79` native ranges): an unclosed
    // $$ flow line owns everything after it, so the fence inside is not
    // a code range — but the span reader still sees $y$ as math and the
    // $$...$$ display span itself when closed.
    // parity: learnharness/src/core/content-reader.ts:79 — spec 06 §2.10
    #[test]
    fn mathflow_suppresses_code_ranges_inside() {
        let spans = read_content_spans("$$\n```\n$y$\n```\n$$");
        assert_eq!(
            spans.iter().map(|s| s.raw()).collect::<Vec<_>>(),
            vec!["$$\n```\n$y$\n```\n$$"]
        );
        assert!(matches!(
            spans.first(),
            Some(ContentSpan::Math { display: true, .. })
        ));
        // A lone $ run on the opener line keeps it a paragraph instead.
        let spans = read_content_spans("$$e<f$ \n---\n`code`\n~~~\n$y$\n~~~ ***");
        assert!(spans.iter().any(|s| matches!(
            s,
            ContentSpan::Code { raw, .. } if raw == "`code`"
        )));
    }

    // Inline code cannot close past the end of its heading line.
    // parity: learnharness/tests/render-markdown.test.tsx:160 — spec 06 §2.10
    #[test]
    fn code_span_cannot_cross_heading_end() {
        let spans = read_content_spans("# head ```\nnotcode $w$\n```");
        assert!(spans
            .iter()
            .all(|s| !matches!(s, ContentSpan::Code { raw, .. } if raw.starts_with("```\n"))));
    }
}
