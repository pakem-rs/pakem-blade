//! Fondasi diagnostik terstruktur, tabel sumber terdeduplikasi (`SourceTable`/`FileId`),
//! dan span UTF-8 zero-copy (`ByteSpan`/`SourceSpan`) tanpa dependensi eksternal (`std` saja).

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// Tingkat keparahan diagnostik (enum `Copy`, bukan string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Tipe input/prop kanonik untuk manifest & slot (enum `Copy`, bukan string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputType {
    Str,
    Int,
    Float,
    Bool,
    Date,
    List,
    Map,
    /// Khusus untuk prop/slot bertipe `SafeHtml`.
    AnyHtml,
}

/// Identitas unik berkas pada [`SourceTable`] (`u32`, menghindari kloning `filename: String` per node).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId(pub u32);

/// Error saat mengelola [`SourceTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticError {
    /// Jumlah berkas yang di-intern mencapai batas `u32::MAX`.
    SourceTableFull,
}

impl fmt::Display for DiagnosticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceTableFull => write!(f, "SourceTable penuh (melebihi batas u32::MAX berkas)"),
        }
    }
}

impl std::error::Error for DiagnosticError {}

/// Tabel path sumber terdeduplikasi; setiap path unik dipetakan ke satu [`FileId`].
#[derive(Debug, Clone, Default)]
pub struct SourceTable {
    paths: Vec<Arc<str>>,
    index: HashMap<Arc<str>, FileId>,
}

impl SourceTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Daftarkan path sumber dan kembalikan [`FileId`]-nya (mengembalikan ID yang sama bila sudah ada).
    pub fn intern(&mut self, path: impl Into<Arc<str>>) -> Result<FileId, DiagnosticError> {
        let arc: Arc<str> = path.into();
        if let Some(&id) = self.index.get(&arc) {
            return Ok(id);
        }
        let idx = self.paths.len();
        if idx >= u32::MAX as usize {
            return Err(DiagnosticError::SourceTableFull);
        }
        let id = FileId(idx as u32);
        self.paths.push(Arc::clone(&arc));
        self.index.insert(arc, id);
        Ok(id)
    }

    #[inline]
    pub fn get(&self, id: FileId) -> Option<&str> {
        self.paths.get(id.0 as usize).map(|s| s.as_ref())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// Rentang byte zero-copy pada source teks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteSpan {
    pub start: u32,
    pub end: u32,
}

impl ByteSpan {
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// Ambil potongan `&str` secara aman; mengembalikan `None` bila keluar batas atau membelah UTF-8.
    #[inline]
    pub fn slice(self, src: &str) -> Option<&str> {
        src.get(self.start as usize..self.end as usize)
    }
}

/// Lokasi sumber lengkap (1-indexed `line` & kolom karakter UTF-8 `col`) merujuk [`FileId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    pub file_id: FileId,
    pub line: u32,
    pub col: u32,
    pub bytes: ByteSpan,
}

impl SourceSpan {
    pub const fn new(file_id: FileId, line: u32, col: u32, bytes: ByteSpan) -> Self {
        Self {
            file_id,
            line,
            col,
            bytes,
        }
    }

    /// Bangun [`SourceSpan`] dari offset byte mentah dengan menghitung `line` dan `col` UTF-8.
    pub fn from_byte_range(file_id: FileId, src: &str, start: usize, end: usize) -> Self {
        let clamped_start = start.min(src.len());
        let clamped_end = end.clamp(clamped_start, src.len());
        let (line, col) = line_col_utf8(src, clamped_start);
        Self {
            file_id,
            line,
            col,
            bytes: ByteSpan::new(
                u32::try_from(clamped_start).unwrap_or(u32::MAX),
                u32::try_from(clamped_end).unwrap_or(u32::MAX),
            ),
        }
    }
}

/// Hitung `(line, col)` berbasis 1 dari `byte_offset`, menangani `\n` dan `\r\n` serta
/// menghitung kolom berdasarkan karakter Unicode (`chars()`), aman untuk offset di luar batas.
pub fn line_col_utf8(src: &str, byte_offset: usize) -> (u32, u32) {
    let mut target = byte_offset.min(src.len());
    while target > 0 && !src.is_char_boundary(target) {
        target -= 1;
    }

    let mut line: u32 = 1;
    let mut col: u32 = 1;
    let mut iter = src[..target].chars().peekable();
    while let Some(ch) = iter.next() {
        if ch == '\r' {
            if iter.peek() == Some(&'\n') {
                let _ = iter.next();
            }
            line = line.saturating_add(1);
            col = 1;
        } else if ch == '\n' {
            line = line.saturating_add(1);
            col = 1;
        } else {
            col = col.saturating_add(1);
        }
    }
    (line, col)
}

/// Diagnostik terstruktur untuk template, manifest, i18n, maupun flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub span: Option<SourceSpan>,
    pub context: Option<Cow<'static, str>>,
    pub hint: Option<&'static str>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code,
            message: message.into(),
            span: None,
            context: None,
            hint: None,
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            code,
            message: message.into(),
            span: None,
            context: None,
            hint: None,
        }
    }

    pub fn with_span(mut self, span: SourceSpan) -> Self {
        self.span = Some(span);
        self
    }

    pub fn with_context(mut self, ctx: impl Into<Cow<'static, str>>) -> Self {
        self.context = Some(ctx.into());
        self
    }

    pub fn with_hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    /// Format satu baris deterministik untuk terminal & AI agent.
    pub fn format_with_table(&self, table: &SourceTable) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = write!(out, "{}[{}]:", self.severity, self.code);
        if let Some(span) = self.span {
            let path = table.get(span.file_id).unwrap_or("<unknown>");
            let _ = write!(out, " {}:{}:{}", path, span.line, span.col);
        }
        if let Some(ref ctx) = self.context {
            let _ = write!(out, " ({})", ctx);
        }
        let _ = write!(out, " - {}", self.message);
        if let Some(hint) = self.hint {
            let _ = write!(out, " Hint: {}", hint);
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}]:", self.severity, self.code)?;
        if let Some(span) = self.span {
            write!(f, " file#{}:{}:{}", span.file_id.0, span.line, span.col)?;
        }
        if let Some(ref ctx) = self.context {
            write!(f, " ({})", ctx)?;
        }
        write!(f, " - {}", self.message)?;
        if let Some(hint) = self.hint {
            write!(f, " Hint: {}", hint)?;
        }
        Ok(())
    }
}

impl std::error::Error for Diagnostic {}

/// Koleksi diagnostik dengan batas maksimum (`max_items`) untuk mencegah banjir diagnostik.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticBag {
    pub items: Vec<Diagnostic>,
    pub max_items: usize,
}

impl Default for DiagnosticBag {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            max_items: 256,
        }
    }
}

impl DiagnosticBag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_items(max_items: usize) -> Self {
        Self {
            items: Vec::new(),
            max_items,
        }
    }

    pub fn push(&mut self, diagnostic: Diagnostic) {
        if self.items.len() < self.max_items {
            self.items.push(diagnostic);
        }
    }

    #[inline]
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    #[inline]
    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    #[inline]
    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }

    pub fn format_all(&self, table: &SourceTable) -> String {
        self.items
            .iter()
            .map(|d| d.format_with_table(table))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_table_intern_deduplicates_paths_and_avoids_duplication() {
        let mut table = SourceTable::new();
        assert!(table.is_empty());

        let id1 = table.intern("views/post.blade.php").unwrap();
        let id2 = table.intern("views/layout.blade.php").unwrap();
        let id1_again = table.intern("views/post.blade.php").unwrap();

        assert_eq!(id1, FileId(0));
        assert_eq!(id2, FileId(1));
        assert_eq!(id1_again, id1);
        assert_eq!(table.len(), 2);
        assert_eq!(table.get(id1), Some("views/post.blade.php"));
        assert_eq!(table.get(FileId(99)), None);
    }

    #[test]
    fn byte_span_slice_returns_none_on_multibyte_cut_or_oob() {
        let text = "Batik Pekalongan — émoji 🎨";
        let emoji_start = text.find('🎨').unwrap();

        // Memotong di tengah byte UTF-8 emoji harus mengembalikan None tanpa panic
        let mid_cut = ByteSpan::new(emoji_start as u32, (emoji_start + 1) as u32);
        assert_eq!(mid_cut.slice(text), None);

        // Di luar batas panjang string -> None
        let oob = ByteSpan::new(0, (text.len() + 5) as u32);
        assert_eq!(oob.slice(text), None);

        // Batas valid -> Some(...)
        let ok = ByteSpan::new(0, 5);
        assert_eq!(ok.slice(text), Some("Batik"));
    }

    #[test]
    fn line_col_utf8_handles_ascii_crlf_and_multibyte_chars() {
        let src = "baris1\r\nCafé 🎨 ok";
        // "baris1\r\n" = 8 bytes -> 'C' pada offset 8 adalah (2, 1)
        assert_eq!(line_col_utf8(src, 8), (2, 1));
        // 'é' adalah 2 byte (offset 11..13); spasi setelah 'é' (offset 13) adalah kolom 5 ("Café" = 4 char)
        assert_eq!(line_col_utf8(src, 13), (2, 5));
        // Setelah emoji 🎨 (4 byte, offset 14..18), spasi di offset 18 adalah kolom 7
        assert_eq!(line_col_utf8(src, 18), (2, 7));
        // Offset melebihi panjang string tidak panic
        let (line, col) = line_col_utf8(src, 9999);
        assert_eq!(line, 2);
        assert!(col > 7);
    }

    #[test]
    fn diagnostic_bag_respects_max_items_and_formats_deterministically() {
        let mut table = SourceTable::new();
        let fid = table.intern("views/post.blade.php").unwrap();

        let d1 = Diagnostic::error("BLADE-E001", "Slot tidak dikenal.")
            .with_span(SourceSpan::new(fid, 14, 9, ByteSpan::new(10, 16)))
            .with_context("slot:header")
            .with_hint("periksa ejaan nama slot.");
        assert_eq!(
            d1.format_with_table(&table),
            "error[BLADE-E001]: views/post.blade.php:14:9 (slot:header) - Slot tidak dikenal. Hint: periksa ejaan nama slot."
        );

        let mut bag = DiagnosticBag::with_max_items(2);
        bag.push(d1);
        bag.push(Diagnostic::warning("BLADE-W001", "Variabel tidak terpakai"));
        bag.push(Diagnostic::error("BLADE-E002", "Harus terpotong cap"));

        assert_eq!(bag.items.len(), 2);
        assert!(bag.has_errors());
        assert_eq!(bag.error_count(), 1);
        assert_eq!(bag.warning_count(), 1);
        assert!(!bag.format_all(&table).contains("BLADE-E002"));
    }
}
