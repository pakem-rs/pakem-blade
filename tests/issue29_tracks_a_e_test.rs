use pakem_blade::cache::{CacheMode, TemplateCache};
use pakem_blade::renderer::{RenderOptions, TemplateResolver, render_cached_with_options};
use pakem_blade::{BladeContext, BladeEngine};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

struct MapResolver(RefCell<HashMap<String, String>>);

impl MapResolver {
    fn new() -> Self {
        Self(RefCell::new(HashMap::new()))
    }
    fn set(&self, k: &str, v: &str) {
        self.0.borrow_mut().insert(k.to_string(), v.to_string());
    }
}

impl TemplateResolver for MapResolver {
    fn resolve(&self, name: &str) -> Option<Cow<'_, str>> {
        self.0.borrow().get(name).map(|s| Cow::Owned(s.clone()))
    }
}

#[test]
fn track_a_transitive_dependency_invalidates_cache_in_dev_mode() {
    let resolver = MapResolver::new();
    resolver.set(
        "page.blade.rs",
        "@extends('layouts/app.blade.rs')\n@section('body')\nHalo\n@endsection",
    );
    resolver.set(
        "layouts/app.blade.rs",
        "<div>@include('partials/nav.blade.rs')|@yield('body')</div>",
    );
    resolver.set("partials/nav.blade.rs", "NAV_V1");

    let engine = BladeEngine::empty();
    let cache = TemplateCache::new(CacheMode::Development);
    let ctx = BladeContext::new();

    let out1 = render_cached_with_options(
        &engine,
        "page.blade.rs",
        &cache,
        &ctx,
        &resolver,
        RenderOptions::default(),
    )
    .expect("render v1");
    assert_eq!(out1, "<div>NAV_V1|\nHalo\n</div>");
    assert_eq!(cache.stats().misses, 1);

    // Hit kedua tanpa perubahan
    let out2 = render_cached_with_options(
        &engine,
        "page.blade.rs",
        &cache,
        &ctx,
        &resolver,
        RenderOptions::default(),
    )
    .expect("render hit");
    assert_eq!(out2, "<div>NAV_V1|\nHalo\n</div>");
    assert_eq!(cache.stats().hits, 1);

    // Ubah cucu dependensi (partials/nav.blade.rs) -> harus meng-invalidate cache page
    resolver.set("partials/nav.blade.rs", "NAV_V2");
    let out3 = render_cached_with_options(
        &engine,
        "page.blade.rs",
        &cache,
        &ctx,
        &resolver,
        RenderOptions::default(),
    )
    .expect("render v2");
    assert_eq!(out3, "<div>NAV_V2|\nHalo\n</div>");
    assert_eq!(cache.stats().misses, 2);
}

#[test]
fn track_e_default_filter_quote_aware_and_preserves_false_and_zero() {
    let engine = BladeEngine::empty();
    let mut ctx = BladeContext::new();
    ctx.insert("empty_str", "");
    ctx.insert("null_val", serde_json::Value::Null);
    ctx.insert("bool_false", false);
    ctx.insert("num_zero", 0);
    ctx.insert("present", "Pekalongan");
    ctx.insert("alt_name", "Batik");

    // String literal containing pipe `|` and comma `,`
    assert_eq!(
        engine.render_string("{{ missing | default(\"Aktif | Arsip\") }}", &ctx),
        "Aktif | Arsip"
    );
    assert_eq!(
        engine.render_string("{{ missing | default(\"A, B\") }}", &ctx),
        "A, B"
    );
    // Missing, null, empty string trigger fallback
    assert_eq!(
        engine.render_string("{{ empty_str | default(\"Kosong\") }}", &ctx),
        "Kosong"
    );
    assert_eq!(
        engine.render_string("{{ null_val | default(\"Nil\") }}", &ctx),
        "Nil"
    );
    // false and 0 are preserved (NOT replaced by default)
    assert_eq!(
        engine.render_string("{{ bool_false | default(\"Ya\") }}", &ctx),
        "false"
    );
    assert_eq!(
        engine.render_string("{{ num_zero | default(\"99\") }}", &ctx),
        "0"
    );
    // Non-empty value preserved
    assert_eq!(
        engine.render_string("{{ present | default(\"Lainnya\") }}", &ctx),
        "Pekalongan"
    );
    // Chained default fallback (A -> B -> literal)
    assert_eq!(
        engine.render_string("{{ missing | default(alt_name) | default(\"Akhir\") }}", &ctx),
        "Batik"
    );
    assert_eq!(
        engine.render_string("{{ missing | default(also_missing) | default(\"Akhir\") }}", &ctx),
        "Akhir"
    );
    // XSS escaping still applies to fallback output
    assert_eq!(
        engine.render_string("{{ missing | default(\"<script>x</script>\") }}", &ctx),
        "&lt;script&gt;x&lt;/script&gt;"
    );
}
