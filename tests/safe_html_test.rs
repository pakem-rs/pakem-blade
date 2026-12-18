//! Uji batas keamanan `SafeHtml` dan `{!! expr !!}` di `pakem-blade`.
//!
//! Pastikan string mentah tidak dapat melewati `BladeContext::insert_raw` pada waktu kompilasi:
//!
//! ```compile_fail
//! use pakem_blade::BladeContext;
//! let mut ctx = BladeContext::new();
//! ctx.insert_raw("body", "<script>alert(1)</script>".to_string());
//! ```
//!
//! ```compile_fail
//! use pakem_blade::SafeHtml;
//! let _bypass = SafeHtml("<script>alert(1)</script>".to_string());
//! ```

use pakem_blade::{BladeContext, BladeEngine, SafeHtml};

#[test]
fn safe_html_clean_strips_xss_and_enforces_rel_noopener() {
    let dirty = r#"<p>Halo <strong>Pekalongan</strong></p><script>alert(1)</script><img src=x onerror=alert(1)><a href="javascript:alert(1)">bad</a><a href="https://pakem.my.id">ok</a>"#;
    let safe = SafeHtml::clean(dirty);
    let out = safe.as_str();

    assert!(!out.contains("<script"));
    assert!(!out.contains("onerror"));
    assert!(!out.contains("javascript:"));

    #[cfg(feature = "sanitize")]
    {
        assert!(out.contains("<p>Halo <strong>Pekalongan</strong></p>"));
        assert!(out.contains(r#"href="https://pakem.my.id""#));
        assert!(out.contains(r#"rel="noopener noreferrer""#));
    }
}

#[test]
fn raw_blade_echo_only_unscapes_safe_html() {
    let engine = BladeEngine::empty();
    let mut ctx = BladeContext::new();
    ctx.insert("untrusted", "<b>raw</b><script>alert(1)</script>");
    ctx.insert_raw("trusted", SafeHtml::clean("<p><strong>Aman</strong></p><script>x</script>"));

    let html = engine
        .render_string_v2("A:{!! $untrusted !!}|B:{!! $trusted !!}", &ctx)
        .expect("render");
    assert!(html.contains("A:&lt;b&gt;raw&lt;/b&gt;&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    #[cfg(feature = "sanitize")]
    assert!(html.contains("B:<p><strong>Aman</strong></p>"));
}
