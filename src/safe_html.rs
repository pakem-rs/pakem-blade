//! Batas HTML aman (`SafeHtml`) untuk mencegah Stored-XSS pada output mentah `{!! expr !!}`.
//!
//! Catatan migrasi: template lama yang mengirim `String` / `&str` biasa ke `{!! expr !!}`
//! kini otomatis di-escape sebagai teks biasa. Gunakan [`SafeHtml::clean`] untuk HTML
//! dari pengguna/CMS, atau [`SafeHtml::trust_raw_unchecked`] hanya untuk HTML internal yang telah diaudit.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

pub(crate) const SAFE_HTML_MARKER_KEY: &str = "__pakem_safe_html";

/// Pembungkus HTML yang telah disanitasi atau ditandai aman secara eksplisit.
///
/// Field dalam bersifat privat agar tidak dapat di-bypass melalui literal tuple `SafeHtml(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeHtml(String);

impl SafeHtml {
    /// Sanitasi HTML mentah menggunakan allowlist tag & atribut yang aman.
    ///
    /// - Dengan feature `sanitize` (`ammonia`): mempertahankan tag format aman (`<p>`, `<strong>`,
    ///   `<em>`, `<ul>`, `<ol>`, `<li>`, `<a href="https://...">`, dll.), menghapus `<script>`,
    ///   `<iframe>`, `<object>`, event handler `on*`, URI `javascript:`/`data:`, dan memaksa
    ///   `rel="noopener noreferrer"` pada tautan.
    /// - Tanpa feature `sanitize`: meng-escape seluruh karakter HTML berbahaya agar tetap aman.
    pub fn clean(raw: &str) -> Self {
        #[cfg(feature = "sanitize")]
        {
            let cleaned = ammonia::Builder::default()
                .link_rel(Some("noopener noreferrer"))
                .clean(raw)
                .to_string();
            Self(cleaned)
        }
        #[cfg(not(feature = "sanitize"))]
        {
            let mut escaped = String::with_capacity(raw.len());
            crate::renderer::push_html_escaped(&mut escaped, raw);
            Self(escaped)
        }
    }

    /// Jalan keluar eksplisit untuk HTML internal yang sudah diaudit keamanannya.
    ///
    /// Mudah diaudit melalui `grep trust_raw_unchecked`. Jangan pernah dipakai untuk input pengguna.
    pub fn trust_raw_unchecked(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// Ambil irisan `&str` isi HTML di dalam `SafeHtml`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for SafeHtml {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry(SAFE_HTML_MARKER_KEY, &self.0)?;
        map.end()
    }
}

/// Trait penanda tipe yang boleh dirender mentah oleh `{!! expr !!}`.
///
/// Sengaja HANYA diimplementasikan untuk `SafeHtml` dan `&SafeHtml` (BUKAN `String` atau `&str`)
/// sehingga bypass `{!! !!}` dengan string mentah ditolak pada waktu kompilasi oleh [`BladeContext::insert_raw`].
pub trait IntoSafeHtml {
    fn into_safe_html(self) -> SafeHtml;
}

impl IntoSafeHtml for SafeHtml {
    fn into_safe_html(self) -> SafeHtml {
        self
    }
}

impl IntoSafeHtml for &SafeHtml {
    fn into_safe_html(self) -> SafeHtml {
        self.clone()
    }
}

/// Dekode entitas HTML standar (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#039;`, `&#39;`, `&apos;`)
/// seperti `htmlspecialchars_decode` pada PHP/Laravel.
pub fn htmlspecialchars_decode(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
