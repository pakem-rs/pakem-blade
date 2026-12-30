pub mod analyzer;
pub mod arena;
pub mod ast;
pub mod cache;
pub mod diagnostic;
pub mod lexer;
#[cfg(feature = "manifest")]
pub mod meta;
pub mod parser;
pub mod renderer;
pub mod safe_html;

pub use analyzer::{
    AnalysisResult, AnalyzerConfig, ComponentContract, DiscoveredComponent, SafeIncludeRoot,
    VisitColor, analyze_dir, analyze_dir_with_config,
};
pub use arena::{
    ArenaLimits, ArenaNode, ArenaTemplate, AttrKind, AttrSpan, NodeId, NodeKind, parse_arena,
    render_arena_into,
};
pub use diagnostic::{
    ByteSpan, Diagnostic, DiagnosticBag, DiagnosticError, FileId, InputType, Severity, SourceSpan,
    SourceTable, line_col_utf8,
};
#[cfg(feature = "manifest")]
pub use meta::{InputMeta, ManifestEntry, SlotKind, SlotMeta};
pub use safe_html::{IntoSafeHtml, SafeHtml};

use std::borrow::Cow;
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};


/// BladeContext — Menyimpan data dan variabel untuk dirender ke dalam template Blade.
/// Mendukung nested properties (dot-notation), array indexing, dan serialisasi data dinamis.
#[derive(Clone, Debug, Default)]
pub struct BladeContext {
    data: HashMap<String, Value>,
    stacks: Arc<Mutex<HashMap<String, Vec<String>>>>,
    once_set: Arc<Mutex<HashSet<String>>>,
}

pub(crate) trait ValueLookup {
    fn lookup_val(&self, key: &str) -> Option<Cow<'_, Value>>;
}

impl ValueLookup for BladeContext {
    fn lookup_val(&self, key: &str) -> Option<Cow<'_, Value>> {
        self.get(key).map(Cow::Borrowed)
    }
}

impl BladeContext {
    pub fn new() -> Self {
        Self {
            data: HashMap::new(),
            stacks: Arc::new(Mutex::new(HashMap::new())),
            once_set: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Push konten ke stack tertentu (`@push('name')`).
    pub fn push_to_stack(&self, name: &str, content: String) {
        if let Ok(mut lock) = self.stacks.lock() {
            lock.entry(name.to_string()).or_default().push(content);
        }
    }

    /// Prepend konten ke stack tertentu (`@prepend('name')`).
    pub fn prepend_to_stack(&self, name: &str, content: String) {
        if let Ok(mut lock) = self.stacks.lock() {
            lock.entry(name.to_string()).or_default().insert(0, content);
        }
    }

    /// Ambil akumulasi konten stack tertentu (`@stack('name')`).
    pub fn get_stack(&self, name: &str) -> String {
        if let Ok(lock) = self.stacks.lock() {
            if let Some(list) = lock.get(name) {
                return list.join("\n");
            }
        }
        String::new()
    }

    /// Cek dan tandai eksekusi blok @once
    pub fn check_and_mark_once(&self, id: &str) -> bool {
        if let Ok(mut lock) = self.once_set.lock() {
            lock.insert(id.to_string())
        } else {
            true
        }
    }

    /// Masukkan data serializable ke dalam context.
    pub fn insert<T: serde::Serialize>(&mut self, key: &str, value: T) {
        let clean_key = key.trim().trim_start_matches('$');
        if let Ok(val) = serde_json::to_value(value) {
            self.data.insert(clean_key.to_string(), val);
        }
    }

    /// Masukkan Value serde_json langsung.
    pub fn insert_val(&mut self, key: &str, value: Value) {
        let clean_key = key.trim().trim_start_matches('$');
        self.data.insert(clean_key.to_string(), value);
    }

    /// Masukkan [`SafeHtml`] untuk dirender mentah pada direktif `{!! expr !!}`.
    ///
    /// Hanya menerima tipe yang mengimplementasikan [`IntoSafeHtml`] (tidak menerima `String`/`&str`).
    pub fn insert_raw(&mut self, key: &str, html: impl IntoSafeHtml) {
        self.insert(key, html.into_safe_html());
    }

    /// Periksa apakah kunci (atau path dot-notation) sudah disetel di dalam context.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Ambil nilai variabel. Mendukung dot-notation (misal: "user.profile.name" atau "items.0.title").
    pub fn get(&self, key: &str) -> Option<&Value> {
        let key = key.trim().trim_start_matches('$');
        let normalized;
        let effective_key = if key.contains('[') || key.contains(".first()") || key.contains("->") {
            normalized = key
                .replace(".first()->", ".0.")
                .replace(".first().", ".0.")
                .replace("->first()->", ".0.")
                .replace("->first().", ".0.")
                .replace("->", ".")
                .replace("['", ".")
                .replace("[\"", ".")
                .replace("']", "")
                .replace("\"]", "")
                .replace('[', ".")
                .replace(']', "");
            &normalized
        } else {
            key
        };

        if !effective_key.contains('.') {
            return self.data.get(effective_key);
        }

        let Some((first, rest)) = effective_key.split_once('.') else {
            return self.data.get(effective_key);
        };
        let curr = self.data.get(first)?;
        Self::walk_value_path(curr, rest)
    }

    pub(crate) fn walk_value_path<'a>(mut curr: &'a Value, rest: &str) -> Option<&'a Value> {
        for part in rest.split('.').filter(|p| !p.is_empty()) {
            if let Some(obj) = curr.as_object() {
                curr = obj.get(part)?;
            } else if let Ok(idx) = part.parse::<usize>() {
                if let Some(arr) = curr.as_array() {
                    curr = arr.get(idx)?;
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        Some(curr)
    }

    /// Cek apakah sebuah key ada di dalam context.
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Cek apakah ada pesan error validasi untuk kolom tertentu.
    /// Cek apakah user memiliki izin tertentu (RBAC support di Blade view)
    pub fn check_user_can(&self, permission: &str) -> bool {
        if let Some(user_val) = self.get("user") {
            if let Some(role) = user_val.get("role").and_then(|r| r.as_str()) {
                if role == "superadmin" || role == "admin" {
                    return true;
                }
            }
            if let Some(perms) = user_val.get("permissions").and_then(|p| p.as_array()) {
                if perms.iter().any(|p| p.as_str() == Some(permission) || p.as_str() == Some("*")) {
                    return true;
                }
            }
        }
        if let Some(perms_val) = self.get("permissions") {
            if let Some(perms) = perms_val.as_array() {
                if perms.iter().any(|p| p.as_str() == Some(permission) || p.as_str() == Some("*")) {
                    return true;
                }
            }
        }
        false
    }

    /// Cek apakah user memiliki peran tertentu (RBAC support di Blade view)
    pub fn check_user_has_role(&self, role: &str) -> bool {
        if let Some(user_val) = self.get("user") {
            if let Some(r) = user_val.get("role").and_then(|r| r.as_str()) {
                return r == role || r == "superadmin";
            }
        }
        false
    }

    pub fn has_error(&self, field: &str) -> bool {
        self.get_error(field).is_some()
    }

    /// Ambil pesan error validasi untuk kolom tertentu jika ada.
    pub fn get_error(&self, field: &str) -> Option<String> {
        let clean_field = field.trim().trim_matches('\'').trim_matches('"');
        let errs = self.get("errors")?;
        if let Some(obj) = errs.as_object() {
            if let Some(val) = obj.get(clean_field) {
                match val {
                    Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
                    Value::Array(arr) if !arr.is_empty() => {
                        if let Some(first) = arr.first() {
                            if let Some(s) = first.as_str() {
                                return Some(s.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    /// Cek apakah suatu nilai bertipe truthy menurut aturan template Blade.
    pub fn is_truthy(val: Option<&Value>) -> bool {
        match val {
            None => false,
            Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                !trimmed.is_empty() && trimmed != "0" && trimmed != "false"
            }
            Some(Value::Array(arr)) => !arr.is_empty(),
            Some(Value::Object(obj)) => !obj.is_empty(),
        }
    }

    /// Tokenizer untuk operator titik (konkatenasi string `.` pada ekspresi Blade).
    /// Contoh: `'storage/images/meals/' . $meal.image` -> `["'storage/images/meals/'", "$meal.image"]`
    pub fn split_concat_tokens(expr: &str) -> Option<Vec<String>> {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut in_single = false;
        let mut in_double = false;
        let chars: Vec<char> = expr.chars().collect();
        let len = chars.len();
        let mut has_concat = false;

        let mut i = 0;
        while i < len {
            let c = chars[i];
            if c == '\'' && !in_double {
                in_single = !in_single;
                current.push(c);
            } else if c == '"' && !in_single {
                in_double = !in_double;
                current.push(c);
            } else if c == '.' && !in_single && !in_double {
                let prev_is_space = i > 0 && chars[i - 1].is_whitespace();
                let next_is_space = i + 1 < len && chars[i + 1].is_whitespace();
                let prev_is_quote = current.trim().ends_with('\'') || current.trim().ends_with('"');
                let next_is_quote = i + 1 < len && (chars[i + 1] == '\'' || chars[i + 1] == '"');

                if prev_is_space || next_is_space || prev_is_quote || next_is_quote {
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        tokens.push(trimmed.to_string());
                    }
                    current.clear();
                    has_concat = true;
                } else {
                    current.push(c);
                }
            } else {
                current.push(c);
            }
            i += 1;
        }

        let trimmed = current.trim();
        if !trimmed.is_empty() {
            tokens.push(trimmed.to_string());
        }

        if has_concat && tokens.len() > 1 {
            Some(tokens)
        } else {
            None
        }
    }

    /// Helper mencari posisi pemisah koma terluar pada pemanggilan fungsi berargumen banyak.
    pub fn find_argument_split(s: &str) -> Option<usize> {
        let mut in_single = false;
        let mut in_double = false;
        let mut bracket_depth = 0;
        let mut paren_depth = 0;
        for (i, c) in s.char_indices() {
            match c {
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '[' if !in_single && !in_double => bracket_depth += 1,
                ']' if !in_single && !in_double && bracket_depth > 0 => bracket_depth -= 1,
                '(' if !in_single && !in_double => paren_depth += 1,
                ')' if !in_single && !in_double && paren_depth > 0 => paren_depth -= 1,
                ',' if !in_single && !in_double && bracket_depth == 0 && paren_depth == 0 => return Some(i),
                _ => {}
            }
        }
        None
    }

    /// Helper mencari token terluar (di luar tanda kurung/kutip).
    pub fn find_token_outside_parens(s: &str, token: &str) -> Option<usize> {
        let mut in_single = false;
        let mut in_double = false;
        let mut paren_depth = 0;
        let mut bracket_depth = 0;
        let tok_bytes = token.as_bytes();
        let tok_len = tok_bytes.len();
        let s_bytes = s.as_bytes();
        let len = s_bytes.len();

        let mut i = 0;
        while i < len {
            let b = s_bytes[i];
            match b {
                b'\'' if !in_double => in_single = !in_single,
                b'"' if !in_single => in_double = !in_double,
                b'(' if !in_single && !in_double => paren_depth += 1,
                b')' if !in_single && !in_double && paren_depth > 0 => paren_depth -= 1,
                b'[' if !in_single && !in_double => bracket_depth += 1,
                b']' if !in_single && !in_double && bracket_depth > 0 => bracket_depth -= 1,
                _ => {
                    if !in_single && !in_double && paren_depth == 0 && bracket_depth == 0 {
                        if i + tok_len <= len && &s_bytes[i..i + tok_len] == tok_bytes {
                            return Some(i);
                        }
                    }
                }
            }
            i += 1;
        }
        None
    }

    /// Helper memecah argumen berdasar koma terluar (misal: "a, [1, 2], 'x, y'") -> ["a", "[1, 2]", "'x, y'"]
    pub fn split_arguments(s: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut rem = s.trim();
        while !rem.is_empty() {
            if let Some(pos) = Self::find_argument_split(rem) {
                args.push(rem[..pos].trim().to_string());
                rem = rem[pos + 1..].trim();
            } else {
                args.push(rem.trim().to_string());
                break;
            }
        }
        args
    }

    /// Helper parsing array/hashmap sintaks Blade PHP:
    /// Contoh: "['title' => $title, 'status' => 'active', 'count' => 5]" atau "compact('item', 'title')"
    pub fn parse_blade_array(raw: &str, ctx: &BladeContext) -> HashMap<String, Value> {
        let mut res = HashMap::new();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return res;
        }

        // Dukungan compact('var1', 'var2')
        if trimmed.starts_with("compact(") && trimmed.ends_with(')') {
            let inside = &trimmed[8..trimmed.len() - 1];
            for var in Self::split_arguments(inside) {
                let var_name = var.trim().trim_matches('\'').trim_matches('"').trim_start_matches('$');
                if let Some(v) = ctx.get(var_name) {
                    res.insert(var_name.to_string(), v.clone());
                }
            }
            return res;
        }

        let inner = if (trimmed.starts_with('[') && trimmed.ends_with(']')) || (trimmed.starts_with("array(") && trimmed.ends_with(')')) {
            if trimmed.starts_with('[') {
                &trimmed[1..trimmed.len() - 1]
            } else {
                &trimmed[6..trimmed.len() - 1]
            }
        } else {
            trimmed
        };

        let pairs = Self::split_arguments(inner);
        for pair in pairs {
            let pair_trim = pair.trim();
            if pair_trim.is_empty() {
                continue;
            }
            if let Some(arrow_pos) = Self::find_token_outside_parens(pair_trim, "=>") {
                let key_raw = pair_trim[..arrow_pos].trim().trim_matches('\'').trim_matches('"');
                let val_raw = pair_trim[arrow_pos + 2..].trim();
                let val_clean = val_raw.trim_start_matches('$');
                if let Some(v) = ctx.get(val_clean) {
                    res.insert(key_raw.to_string(), v.clone());
                } else {
                    let evaled = ctx.eval_val(val_raw);
                    if let Ok(num) = evaled.parse::<i64>() {
                        res.insert(key_raw.to_string(), serde_json::json!(num));
                    } else if let Ok(f) = evaled.parse::<f64>() {
                        res.insert(key_raw.to_string(), serde_json::json!(f));
                    } else if evaled == "true" {
                        res.insert(key_raw.to_string(), serde_json::json!(true));
                    } else if evaled == "false" {
                        res.insert(key_raw.to_string(), serde_json::json!(false));
                    } else {
                        res.insert(key_raw.to_string(), serde_json::json!(evaled));
                    }
                }
            }
        }
        res
    }

    /// Helper format angka ribuan (e.g. 15000 -> "15.000" atau "15,000").
    pub fn format_thousands(val_str: &str, sep: char) -> String {
        let trimmed = val_str.trim();
        if let Ok(num) = trimmed.parse::<i64>() {
            let num_str = num.abs().to_string();
            let mut res = String::new();
            let len = num_str.len();
            for (i, c) in num_str.chars().enumerate() {
                if i > 0 && (len - i) % 3 == 0 {
                    res.push(sep);
                }
                res.push(c);
            }
            if num < 0 {
                format!("-{}", res)
            } else {
                res
            }
        } else if let Ok(num) = trimmed.parse::<f64>() {
            let rounded = num.round() as i64;
            Self::format_thousands(&rounded.to_string(), sep)
        } else {
            trimmed.to_string()
        }
    }

    /// Helper parsing komponen tanggal (day, month, year) dari string format database.
    pub fn parse_date_parts(raw: &str) -> Option<(u32, u32, i32)> {
        let trimmed = raw.trim();
        let date_part = trimmed.split_whitespace().next().unwrap_or(trimmed);
        let sep = if date_part.contains('-') { '-' } else if date_part.contains('/') { '/' } else { return None; };
        let parts: Vec<&str> = date_part.split(sep).collect();
        if parts.len() == 3 {
            if parts[0].len() == 4 {
                let year = parts[0].parse::<i32>().ok()?;
                let month = parts[1].parse::<u32>().ok()?;
                let day = parts[2].parse::<u32>().ok()?;
                if (1..=12).contains(&month) && (1..=31).contains(&day) {
                    return Some((day, month, year));
                }
            } else if parts[2].len() == 4 {
                let day = parts[0].parse::<u32>().ok()?;
                let month = parts[1].parse::<u32>().ok()?;
                let year = parts[2].parse::<i32>().ok()?;
                if (1..=12).contains(&month) && (1..=31).contains(&day) {
                    return Some((day, month, year));
                }
            }
        }
        None
    }

    /// Helper format tanggal PHP (e.g. 'd F Y', 'd M', 'd M Y').
    pub fn format_php_date(format_str: &str, raw_date: &str) -> String {
        let (day, month, year) = if let Some(parts) = Self::parse_date_parts(raw_date) {
            parts
        } else {
            let now = chrono::Local::now();
            use chrono::Datelike;
            (now.day(), now.month(), now.year())
        };

        const ENG_MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        const ENG_MONTHS_FULL: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

        let m_idx = (month.max(1).min(12) - 1) as usize;

        let mut res = String::new();
        for c in format_str.chars() {
            match c {
                'd' => res.push_str(&format!("{:02}", day)),
                'j' => res.push_str(&day.to_string()),
                'F' => res.push_str(ENG_MONTHS_FULL[m_idx]),
                'M' => res.push_str(ENG_MONTHS_SHORT[m_idx]),
                'm' => res.push_str(&format!("{:02}", month)),
                'Y' => res.push_str(&year.to_string()),
                'y' => res.push_str(&format!("{:02}", year.rem_euclid(100))),
                other => res.push(other),
            }
        }
        res
    }

    /// Helper format tanggal Indonesia (e.g. 20 Mei 2024).
    pub fn format_tanggal_indo(raw_date: &str) -> String {
        if let Some((day, month, year)) = Self::parse_date_parts(raw_date) {
            const INDO_MONTHS_FULL: [&str; 12] = ["Januari", "Februari", "Maret", "April", "Mei", "Juni", "Juli", "Agustus", "September", "Oktober", "November", "Desember"];
            let m_idx = (month.max(1).min(12) - 1) as usize;
            format!("{} {} {}", day, INDO_MONTHS_FULL[m_idx], year)
        } else {
            raw_date.trim().to_string()
        }
    }

    /// Helper format tanggal Inggris (e.g. 20 May 2024).
    pub fn format_tanggal_eng(raw_date: &str) -> String {
        if let Some((day, month, year)) = Self::parse_date_parts(raw_date) {
            const ENG_MONTHS_FULL: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
            let m_idx = (month.max(1).min(12) - 1) as usize;
            format!("{} {} {}", day, ENG_MONTHS_FULL[m_idx], year)
        } else {
            raw_date.trim().to_string()
        }
    }

    pub fn eval_val(&self, expr: &str) -> String {
        self.eval_val_with(self, expr)
    }

    /// Evaluasi nilai ekspresi variabel/literal menjadi String.
    /// Mendukung null coalescing: `$name ?? 'Default'`
    pub(crate) fn eval_val_with<L: ValueLookup + ?Sized>(&self, lookup: &L, expr: &str) -> String {
        let expr = expr.trim();
        if expr.is_empty() {
            return String::new();
        }

        // Hapus tanda kurung terluar jika benar-benar melingkupi seluruh ekspresi: ( expr )
        if expr.starts_with('(') && expr.ends_with(')') {
            let mut depth = 0;
            let mut can_strip = true;
            for (i, c) in expr.char_indices() {
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 && i < expr.len() - 1 {
                        can_strip = false;
                        break;
                    }
                }
            }
            if can_strip && depth == 0 {
                let inner = expr[1..expr.len() - 1].trim();
                return self.eval_val_with(lookup, inner);
            }
        }

        // Operasi biner aritmatika sederhana di luar tanda kurung: expr1 - expr2 atau expr1 + expr2
        if let Some(idx) = Self::find_token_outside_parens(expr, "-") {
            let left_val = self.eval_val_with(lookup, &expr[..idx]);
            let right_val = self.eval_val_with(lookup, &expr[idx + 1..]);
            if let (Ok(n1), Ok(n2)) = (left_val.parse::<f64>(), right_val.parse::<f64>()) {
                return (n1 - n2).to_string();
            }
        }
        if let Some(idx) = Self::find_token_outside_parens(expr, "+") {
            let left_val = self.eval_val_with(lookup, &expr[..idx]);
            let right_val = self.eval_val_with(lookup, &expr[idx + 1..]);
            if let (Ok(n1), Ok(n2)) = (left_val.parse::<f64>(), right_val.parse::<f64>()) {
                return (n1 + n2).to_string();
            }
        }

        // Null coalescing di luar tanda kurung: expr1 ?? expr2
        if let Some(idx) = Self::find_token_outside_parens(expr, "??") {
            let left = expr[..idx].trim();
            let right = expr[idx + 2..].trim();
            let val = self.eval_val_with(lookup, left);
            if !val.is_empty() {
                return val;
            } else {
                return self.eval_val_with(lookup, right);
            }
        }

        // Operator ternary: cond ? expr1 : expr2
        if let Some(q_idx) = Self::find_token_outside_parens(expr, "?") {
            if !expr[q_idx..].starts_with("??") && (q_idx == 0 || expr.as_bytes()[q_idx - 1] != b'?') {
                if let Some(colon_rel) = Self::find_token_outside_parens(&expr[q_idx + 1..], ":") {
                    let colon_idx = q_idx + 1 + colon_rel;
                    let cond = expr[..q_idx].trim();
                    let true_val = expr[q_idx + 1..colon_idx].trim();
                    let false_val = expr[colon_idx + 1..].trim();
                    if self.eval_truthy_with(lookup, cond) {
                        return self.eval_val_with(lookup, true_val);
                    } else {
                        return self.eval_val_with(lookup, false_val);
                    }
                }
            }
        }

        // String literal: '...' atau "..."
        if (expr.starts_with('\'') && expr.ends_with('\'') && expr.len() >= 2)
            || (expr.starts_with('"') && expr.ends_with('"') && expr.len() >= 2)
        {
            return expr[1..expr.len() - 1].to_string();
        }

        // Boolean literal
        if expr == "true" {
            return "true".to_string();
        }
        if expr == "false" {
            return "false".to_string();
        }

        // Number literal
        if expr.parse::<f64>().is_ok() {
            return expr.to_string();
        }

        // Helper PHP/Blade: count($var)
        if expr.starts_with("count(") && expr.ends_with(')') {
            let inner = expr[6..expr.len() - 1].trim();
            let var = inner.trim_start_matches('$');
            if let Some(val) = lookup.lookup_val(var) {
                return match val.as_ref() {
                    Value::Array(a) => a.len().to_string(),
                    Value::Object(o) => o.len().to_string(),
                    Value::String(s) => if s.is_empty() { "0".to_string() } else { s.len().to_string() },
                    Value::Null => "0".to_string(),
                    _ => "1".to_string(),
                };
            }
            return "0".to_string();
        }

        // Method call: $var.count() atau $var->count()
        if let Some(prefix) = expr.strip_suffix(".count()").or_else(|| expr.strip_suffix("->count()")) {
            let var = prefix.trim().trim_start_matches('$');
            if let Some(val) = lookup.lookup_val(var) {
                return match val.as_ref() {
                    Value::Array(a) => a.len().to_string(),
                    Value::Object(o) => o.len().to_string(),
                    Value::String(s) => if s.is_empty() { "0".to_string() } else { s.len().to_string() },
                    Value::Null => "0".to_string(),
                    _ => "1".to_string(),
                };
            }
            return "0".to_string();
        }

        // Helper: old('field', 'default')
        if expr.starts_with("old(") && expr.ends_with(')') {
            let inner = expr[4..expr.len() - 1].trim();
            let parts: Vec<&str> = inner.splitn(2, ',').collect();
            let field = parts[0].trim().trim_matches('\'').trim_matches('"');
            let default_val = if parts.len() > 1 {
                self.eval_val_with(lookup, parts[1].trim())
            } else {
                String::new()
            };

            if let Some(old_val) = self.get("old") {
                if let Some(obj) = old_val.as_object() {
                    if let Some(val) = obj.get(field) {
                        match val {
                            Value::String(s) => return s.clone(),
                            Value::Number(n) => return n.to_string(),
                            Value::Bool(b) => return b.to_string(),
                            Value::Null => {},
                            other => return other.to_string(),
                        }
                    }
                }
            }
            return default_val;
        }

        // Helper: asset('path')
        if expr.starts_with("asset(") && expr.ends_with(')') {
            let inner = expr[6..expr.len() - 1].trim();
            let raw_eval = self.eval_val_with(lookup, inner);
            let raw = raw_eval.trim().trim_matches('\'').trim_matches('"');
            if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("//") {
                return raw.to_string();
            }
            let clean = raw.trim_start_matches('/');
            return format!("/{}", clean);
        }

        // Helper: mix('path')
        if expr.starts_with("mix(") && expr.ends_with(')') {
            let inner = expr[4..expr.len() - 1].trim();
            let raw_eval = self.eval_val_with(lookup, inner);
            let raw = raw_eval.trim().trim_matches('\'').trim_matches('"');
            let clean = raw.trim_start_matches('/');
            return format!("/{}", clean);
        }

        // Helper: route('name', ...)
        if expr.starts_with("route(") && expr.ends_with(')') {
            let inner = expr[6..expr.len() - 1].trim();
            let (first_arg, second_arg) = if let Some(comma_pos) = Self::find_argument_split(inner) {
                (&inner[..comma_pos], Some(&inner[comma_pos + 1..]))
            } else {
                (inner, None)
            };
            let route_name = first_arg.trim().trim_matches('\'').trim_matches('"');
            if let Some(second) = second_arg {
                let second = second.trim();
                let param_val = if second.starts_with('[') && second.ends_with(']') {
                    let inside = &second[1..second.len() - 1];
                    if let Some(arrow_pos) = inside.find("=>") {
                        let rhs = inside[arrow_pos + 2..].trim();
                        self.eval_val_with(lookup, rhs)
                    } else {
                        self.eval_val_with(lookup, inside.trim())
                    }
                } else {
                    self.eval_val_with(lookup, second)
                };
                let clean_name = route_name.trim_start_matches('/');
                let clean_param = param_val.trim().trim_matches('\'').trim_matches('"');
                if !clean_param.is_empty() {
                    return format!("/{}/{}", clean_name, clean_param);
                } else {
                    return format!("/{}", clean_name);
                }
            } else {
                let clean_name = route_name.trim_start_matches('/');
                return format!("/{}", clean_name);
            }
        }

        // Helper: url('path')
        if expr.starts_with("url(") && expr.ends_with(')') {
            let inner = expr[4..expr.len() - 1].trim();
            let raw_eval = self.eval_val_with(lookup, inner);
            let raw = raw_eval.trim().trim_matches('\'').trim_matches('"');
            if raw.starts_with("http://") || raw.starts_with("https://") {
                return raw.to_string();
            }
            let clean = raw.trim_start_matches('/');
            return format!("/{}", clean);
        }

        // Helper: request()->is(...) / request()->routeIs(...)
        if (expr.starts_with("request()->is(") || expr.starts_with("request()->routeIs(") || expr.starts_with("request.is(") || expr.starts_with("request.routeIs(")) && expr.ends_with(')') {
            let open = expr.rfind('(').unwrap();
            let inner = expr[open + 1..expr.len() - 1].trim();
            let pattern = self.eval_val_with(lookup, inner).trim().trim_matches('\'').trim_matches('"').to_string();
            let curr_path = self.get("request_path")
                .or_else(|| self.get("current_route"))
                .or_else(|| self.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let clean_pattern = pattern.trim_start_matches('/');
            let clean_curr = curr_path.trim_start_matches('/');
            let matches = if clean_pattern.ends_with('*') {
                clean_curr.starts_with(clean_pattern.trim_end_matches('*'))
            } else {
                clean_curr == clean_pattern
            };
            return if matches { "1".to_string() } else { String::new() };
        }

        // Helper: session('key', 'default')
        if expr.starts_with("session(") && expr.ends_with(')') {
            let inner = expr[8..expr.len() - 1].trim();
            if inner.is_empty() {
                return String::new();
            }
            let (key_arg, def_arg) = if let Some(comma) = Self::find_argument_split(inner) {
                (inner[..comma].trim(), Some(inner[comma + 1..].trim()))
            } else {
                (inner, None)
            };
            let key = key_arg.trim_matches('\'').trim_matches('"');
            let session_key = format!("session.{}", key);
            if let Some(val) = self.get(&session_key).or_else(|| self.get(key)) {
                match val {
                    Value::String(s) => return s.clone(),
                    Value::Number(n) => return n.to_string(),
                    Value::Bool(b) => return b.to_string(),
                    Value::Null => {},
                    other => return other.to_string(),
                }
            }
            if let Some(def) = def_arg {
                return self.eval_val_with(lookup, def);
            }
            return String::new();
        }

        // Helper: auth()->check(), auth()->id(), auth()->user()->prop, Auth::user()->prop
        if expr == "auth()->check()" {
            return if self.get("user").is_some() { "1".to_string() } else { String::new() };
        }
        if expr == "auth()->id()" {
            if let Some(id) = self.get("user.id") {
                return id.to_string();
            }
            return String::new();
        }
        if expr.starts_with("auth()->user()->") {
            let prop = &expr[16..];
            let key = format!("user.{}", prop);
            if let Some(val) = self.get(&key) {
                match val {
                    Value::String(s) => return s.clone(),
                    Value::Number(n) => return n.to_string(),
                    Value::Bool(b) => return b.to_string(),
                    _ => return val.to_string(),
                }
            }
            return String::new();
        }
        if expr.starts_with("Auth::user()->") {
            let prop = &expr[14..];
            let key = format!("user.{}", prop);
            if let Some(val) = self.get(&key) {
                match val {
                    Value::String(s) => return s.clone(),
                    Value::Number(n) => return n.to_string(),
                    Value::Bool(b) => return b.to_string(),
                    _ => return val.to_string(),
                }
            }
            return String::new();
        }

        // Helper: Str::limit($text, limit), str_limit($text, limit), Str::slug($text)
        if (expr.starts_with("Str::limit(") || expr.starts_with("str_limit(")) && expr.ends_with(')') {
            let open = expr.find('(').unwrap();
            let inner = expr[open + 1..expr.len() - 1].trim();
            let parts = Self::split_arguments(inner);
            if !parts.is_empty() {
                let text = self.eval_val_with(lookup, &parts[0]);
                let limit: usize = parts.get(1).and_then(|p| p.parse().ok()).unwrap_or(100);
                let end_str = parts.get(2).map(|p| p.trim().trim_matches('\'').trim_matches('"')).unwrap_or("...");
                let chars: Vec<char> = text.chars().collect();
                if chars.len() > limit {
                    let truncated: String = chars[..limit].iter().collect();
                    return format!("{}{}", truncated, end_str);
                } else {
                    return text;
                }
            }
            return String::new();
        }
        if expr.starts_with("Str::slug(") && expr.ends_with(')') {
            let inner = expr[10..expr.len() - 1].trim();
            let text = self.eval_val_with(lookup, inner);
            return BladeEngine::slug(&text);
        }

        // String Helpers: strtoupper, strtolower, ucfirst, ucwords, substr, str_replace
        if expr.starts_with("strtoupper(") && expr.ends_with(')') {
            let inner = expr[11..expr.len() - 1].trim();
            return self.eval_val_with(lookup, inner).to_uppercase();
        }
        if expr.starts_with("strtolower(") && expr.ends_with(')') {
            let inner = expr[11..expr.len() - 1].trim();
            return self.eval_val_with(lookup, inner).to_lowercase();
        }
        if expr.starts_with("ucfirst(") && expr.ends_with(')') {
            let inner = expr[8..expr.len() - 1].trim();
            let s = self.eval_val_with(lookup, inner);
            let mut chars = s.chars();
            return match chars.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
            };
        }
        if expr.starts_with("ucwords(") && expr.ends_with(')') {
            let inner = expr[8..expr.len() - 1].trim();
            let s = self.eval_val_with(lookup, inner);
            return s.split_whitespace()
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        None => String::new(),
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
        }
        if expr.starts_with("substr(") && expr.ends_with(')') {
            let inner = expr[7..expr.len() - 1].trim();
            let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
            if !parts.is_empty() {
                let s = self.eval_val_with(lookup, parts[0]);
                let start: usize = parts.get(1).and_then(|p| p.parse().ok()).unwrap_or(0);
                let chars: Vec<char> = s.chars().collect();
                if start >= chars.len() {
                    return String::new();
                }
                if let Some(len_str) = parts.get(2) {
                    if let Ok(len) = len_str.parse::<usize>() {
                        let end = (start + len).min(chars.len());
                        return chars[start..end].iter().collect();
                    }
                }
                return chars[start..].iter().collect();
            }
            return String::new();
        }
        if expr.starts_with("str_replace(") && expr.ends_with(')') {
            let inner = expr[12..expr.len() - 1].trim();
            let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
            if parts.len() >= 3 {
                let search = self.eval_val_with(lookup, parts[0]);
                let replace = self.eval_val_with(lookup, parts[1]);
                let subject = self.eval_val_with(lookup, parts[2]);
                return subject.replace(&search, &replace);
            }
            return String::new();
        }

        // Date Helpers: date('format', strtotime($var)), tanggalOnly($var), tanggalInggris($var)
        if expr.starts_with("date(") && expr.ends_with(')') {
            let inner = expr[5..expr.len() - 1].trim();
            let (first_arg, second_arg) = if let Some(comma_pos) = Self::find_argument_split(inner) {
                (&inner[..comma_pos], Some(&inner[comma_pos + 1..]))
            } else {
                (inner, None)
            };
            let format_str = first_arg.trim().trim_matches('\'').trim_matches('"');
            let raw_date = if let Some(second) = second_arg {
                let second = second.trim();
                if second.starts_with("strtotime(") && second.ends_with(')') {
                    let inside = &second[10..second.len() - 1];
                    self.eval_val_with(lookup, inside.trim())
                } else {
                    self.eval_val_with(lookup, second)
                }
            } else {
                String::new()
            };
            return Self::format_php_date(format_str, &raw_date);
        }
        if expr.starts_with("tanggalOnly(") && expr.ends_with(')') {
            let inner = expr[12..expr.len() - 1].trim();
            let raw_date = self.eval_val_with(lookup, inner);
            return Self::format_tanggal_indo(&raw_date);
        }
        if expr.starts_with("tanggalInggris(") && expr.ends_with(')') {
            let inner = expr[15..expr.len() - 1].trim();
            let raw_date = self.eval_val_with(lookup, inner);
            return Self::format_tanggal_eng(&raw_date);
        }

        // Currency / Number Helpers: uang, ribuan, number_format
        if (expr.starts_with("uang(") || expr.starts_with("ribuan(")) && expr.ends_with(')') {
            let open = expr.find('(').unwrap();
            let inner = expr[open + 1..expr.len() - 1].trim();
            let val_str = self.eval_val_with(lookup, inner);
            return Self::format_thousands(&val_str, '.');
        }
        if expr.starts_with("number_format(") && expr.ends_with(')') {
            let inner = expr[14..expr.len() - 1].trim();
            let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
            let val_str = self.eval_val_with(lookup, parts[0]);
            let sep = if parts.len() >= 4 {
                parts[3].trim_matches('\'').trim_matches('"').chars().next().unwrap_or(',')
            } else {
                ','
            };
            return Self::format_thousands(&val_str, sep);
        }

        // Localization & Translation Helpers: __, trans, app()->getLocale()
        if (expr.starts_with("__(") || expr.starts_with("trans(")) && expr.ends_with(')') {
            let open = expr.find('(').unwrap();
            let inner = expr[open + 1..expr.len() - 1].trim();
            let parts: Vec<&str> = inner.splitn(2, ',').collect();
            let key = parts[0].trim().trim_matches('\'').trim_matches('"');
            return key.to_string();
        }
        if expr == "app()->getLocale()" || expr == "app()->currentLocale()" {
            return "id".to_string();
        }
        if expr == "csrf_token()" || expr == "csrf_token" {
            if let Some(t) = self.get("csrf_token") {
                if let Some(s) = t.as_str() {
                    return s.to_string();
                }
            }
            return String::new();
        }

        // Konkatenasi string dengan operator titik (.)
        // Contoh: 'storage/images/meals/' . $meal.image
        if let Some(tokens) = Self::split_concat_tokens(expr) {
            let mut res = String::new();
            for tok in tokens {
                res.push_str(&self.eval_val_with(lookup, &tok));
            }
            return res;
        }

        // Variable lookup
        if let Some(val) = lookup.lookup_val(expr) {
            match val.as_ref() {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => String::new(),
                v => v.to_string(),
            }
        } else {
            String::new()
        }
    }

    pub fn eval_truthy(&self, expr: &str) -> bool {
        self.eval_truthy_with(self, expr)
    }

    pub(crate) fn eval_truthy_with<L: ValueLookup + ?Sized>(&self, lookup: &L, expr: &str) -> bool {
        let expr = expr.trim();
        if expr.is_empty() {
            return false;
        }

        // Hapus tanda kurung terluar jika benar-benar melingkupi seluruh ekspresi: ( expr )
        if expr.starts_with('(') && expr.ends_with(')') {
            let mut depth = 0;
            let mut can_strip = true;
            for (i, c) in expr.char_indices() {
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 && i < expr.len() - 1 {
                        can_strip = false;
                        break;
                    }
                }
            }
            if can_strip && depth == 0 {
                let inner = &expr[1..expr.len() - 1];
                return self.eval_truthy_with(lookup, inner);
            }
        }

        // Logical OR: ||
        if let Some(idx) = expr.find("||") {
            let left = &expr[..idx];
            let right = &expr[idx + 2..];
            return self.eval_truthy_with(lookup, left) || self.eval_truthy_with(lookup, right);
        }

        // Logical AND: &&
        if let Some(idx) = expr.find("&&") {
            let left = &expr[..idx];
            let right = &expr[idx + 2..];
            return self.eval_truthy_with(lookup, left) && self.eval_truthy_with(lookup, right);
        }

        // Unary NOT: !expr
        if expr.starts_with('!') {
            return !self.eval_truthy_with(lookup, &expr[1..]);
        }

        // Special helpers:
        // auth() / auth
        if expr == "auth" || expr == "auth()" {
            let uid = self.get("user_id").or_else(|| self.get("user")).or_else(|| self.get("auth"));
            return Self::is_truthy(uid);
        }
        // guest() / guest
        if expr == "guest" || expr == "guest()" {
            let uid = self.get("user_id").or_else(|| self.get("user")).or_else(|| self.get("auth"));
            return !Self::is_truthy(uid);
        }
        // can('permission')
        if expr.starts_with("can(") && expr.ends_with(')') {
            let perm = expr[4..expr.len() - 1].trim().trim_matches('\'').trim_matches('"');
            return self.check_user_can(perm);
        }
        // cannot('permission')
        if expr.starts_with("cannot(") && expr.ends_with(')') {
            let perm = expr[7..expr.len() - 1].trim().trim_matches('\'').trim_matches('"');
            return !self.check_user_can(perm);
        }
        // role('role')
        if expr.starts_with("role(") && expr.ends_with(')') {
            let role_name = expr[5..expr.len() - 1].trim().trim_matches('\'').trim_matches('"');
            return self.check_user_has_role(role_name);
        }
        // isset($var)
        if expr.starts_with("isset(") && expr.ends_with(')') {
            let var = &expr[6..expr.len() - 1].trim();
            return lookup.lookup_val(var).is_some() && !lookup.lookup_val(var).unwrap().is_null();
        }
        // empty($var)
        if expr.starts_with("empty(") && expr.ends_with(')') {
            let var = &expr[6..expr.len() - 1].trim();
            return !Self::is_truthy(lookup.lookup_val(var).as_deref());
        }
        // count($var)
        if expr.starts_with("count(") && expr.ends_with(')') {
            return self.eval_val_with(lookup, expr).parse::<f64>().map(|n| n > 0.0).unwrap_or(false);
        }
        // $var.count() / $var->count()
        if expr.ends_with(".count()") || expr.ends_with("->count()") {
            return self.eval_val_with(lookup, expr).parse::<f64>().map(|n| n > 0.0).unwrap_or(false);
        }
        // production / production()
        if expr == "production" || expr == "production()" {
            let env = self.get("env").and_then(|v| v.as_str()).unwrap_or("");
            return env == "production" || env == "prod" || std::env::var("APP_ENV").unwrap_or_default() == "production";
        }
        // env('local', 'staging')
        if expr.starts_with("env(") && expr.ends_with(')') {
            let args = &expr[4..expr.len() - 1];
            let current_env = self.get("env").and_then(|v| v.as_str())
                .unwrap_or_else(|| "local");
            for arg in args.split(',') {
                let clean_arg = arg.trim().trim_matches('\'').trim_matches('"');
                if clean_arg == current_env {
                    return true;
                }
            }
            return false;
        }

        // error('field') / hasError('field')
        if (expr.starts_with("error(") && expr.ends_with(')')) || (expr.starts_with("hasError(") && expr.ends_with(')')) {
            let open = expr.find('(').unwrap();
            let field = expr[open + 1..expr.len() - 1].trim();
            return self.has_error(field);
        }

        // anyErrors / errors.any / $errors->any() / errors
        if expr == "errors" || expr == "errors()" || expr == "$errors->any()" || expr == "errors.any" || expr == "anyErrors" {
            if let Some(val) = self.get("errors") {
                if let Some(obj) = val.as_object() {
                    return !obj.is_empty();
                }
            }
            return false;
        }

        // Perbandingan: ===, ==, !=, >=, <=, >, < (di luar tanda kurung/kutip)
        for op in &["===", "==", "!=", ">=", "<=", ">", "<"] {
            if let Some(idx) = Self::find_token_outside_parens(expr, op) {
                // Lewati '>' jika merupakan bagian dari operator panah '->'
                if *op == ">" && idx > 0 && expr.as_bytes()[idx - 1] == b'-' {
                    continue;
                }
                let left = self.eval_val_with(lookup, &expr[..idx]);
                let right = self.eval_val_with(lookup, &expr[idx + op.len()..]);

                // Perbandingan numerik jika kedua sisi angka
                if let (Ok(n1), Ok(n2)) = (left.parse::<f64>(), right.parse::<f64>()) {
                    return match *op {
                        "===" | "==" => (n1 - n2).abs() < f64::EPSILON,
                        "!=" => (n1 - n2).abs() >= f64::EPSILON,
                        ">=" => n1 >= n2,
                        "<=" => n1 <= n2,
                        ">" => n1 > n2,
                        "<" => n1 < n2,
                        _ => false,
                    };
                }

                // Perbandingan string
                return match *op {
                    "===" | "==" => left == right,
                    "!=" => left != right,
                    ">=" => left >= right,
                    "<=" => left <= right,
                    ">" => left > right,
                    "<" => left < right,
                    _ => false,
                };
            }
        }

        // Boolean literal
        if expr == "true" {
            return true;
        }
        if expr == "false" {
            return false;
        }

        if let Some(val) = lookup.lookup_val(expr) {
            return Self::is_truthy(Some(val.as_ref()));
        }

        let evaled = self.eval_val_with(lookup, expr);
        if !evaled.is_empty() && evaled != "0" && evaled != "false" {
            return true;
        }

        false
    }
}

/// Interface runner untuk mengeksekusi plugin pihak ketiga (misal WASM Sandbox / Indonesian Script)
#[cfg(any(feature = "wasm", feature = "indonesian-script"))]
pub trait BladePluginRunner: Send + Sync {
    #[cfg(feature = "wasm")]
    fn call_filter(&self, plugin_name: &str, func_name: &str, arg: &str) -> Result<String, String> {
        let _ = (plugin_name, func_name, arg);
        Err("No plugin runner configured".to_string())
    }

    #[cfg(feature = "indonesian-script")]
    fn eval_is_script(&self, script_path: &str, func_name: &str, args: &[Value]) -> Result<Value, String> {
        let _ = (script_path, func_name, args);
        Err("No script runner configured".to_string())
    }
}

/// Runner default kosong (No-op)
#[cfg(any(feature = "wasm", feature = "indonesian-script"))]
#[derive(Default, Clone)]
pub struct NoopPluginRunner;
#[cfg(any(feature = "wasm", feature = "indonesian-script"))]
impl BladePluginRunner for NoopPluginRunner {}

pub type BladeFunction = Arc<dyn Fn(&[Value]) -> Result<String, String> + Send + Sync>;

/// BladeEngine — Pure Native Blade Templating Engine for Rust.
/// Sangat cepat, tanpa alokasi berat, mendukung layout inheritance, loop variables,
/// conditional directives, serta filter pipeline.
pub struct BladeEngine {
    pub templates: HashMap<String, String>,
    pub functions: HashMap<String, BladeFunction>,
    #[cfg(any(feature = "wasm", feature = "indonesian-script"))]
    pub plugin_runner: Arc<dyn BladePluginRunner>,
    #[cfg(feature = "wasm")]
    pub wasm_filters: HashMap<String, (String, String)>,
}

impl Default for BladeEngine {
    fn default() -> Self {
        Self::empty()
    }
}



pub type CustomDirectiveHandler = std::sync::Arc<dyn Fn(&str, &BladeEngine, &BladeContext) -> String + Send + Sync>;

#[derive(Clone)]
pub struct RegisteredDirective {
    pub name: String,
    pub re_args: Regex,
    pub re_no_args: Regex,
    pub handler: CustomDirectiveHandler,
}

static GLOBAL_DIRECTIVES: std::sync::OnceLock<std::sync::RwLock<std::collections::HashMap<String, RegisteredDirective>>> = std::sync::OnceLock::new();

/// Daftarkan custom directive ke Blade engine secara global.
/// Contoh: `@directiveName` atau `@directiveName(argumen)`
pub fn register_global_directive<F>(name: &str, handler: F)
where
    F: Fn(&str, &BladeEngine, &BladeContext) -> String + Send + Sync + 'static,
{
    let lock = GLOBAL_DIRECTIVES.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()));
    let pattern_args = format!(r#"@{}\s*\((.*?)\)"#, regex::escape(name));
    let pattern_no_args = format!(r#"@{}\b"#, regex::escape(name));
    let re_args = Regex::new(&pattern_args).expect("Valid regex for custom directive with args");
    let re_no_args = Regex::new(&pattern_no_args).expect("Valid regex for custom directive without args");

    let mut map = lock.write().unwrap();
    map.insert(
        name.to_string(),
        RegisteredDirective {
            name: name.to_string(),
            re_args,
            re_no_args,
            handler: std::sync::Arc::new(handler),
        },
    );
}

impl BladeEngine {
    /// Membuat BladeEngine kosong (tanpa membaca views path, cocok untuk test/memory engine)
    pub fn empty() -> Self {
        Self {
            templates: HashMap::new(),
            functions: HashMap::new(),
            #[cfg(any(feature = "wasm", feature = "indonesian-script"))]
            plugin_runner: Arc::new(NoopPluginRunner),
            #[cfg(feature = "wasm")]
            wasm_filters: HashMap::new(),
        }
    }

    pub fn new() -> Self {
        let mut engine = Self::empty();
        engine.reload_templates("resources/views");
        engine
    }

    /// Daftarkan fungsi helper kustom yang dapat dipanggil dari template Blade (misal `route(...)`, `url(...)`).
    pub fn register_function<F>(&mut self, name: &str, func: F)
    where
        F: Fn(&[Value]) -> Result<String, String> + Send + Sync + 'static,
    {
        self.functions.insert(name.to_string(), Arc::new(func));
    }

    /// Pasang plugin_runner kustom/global (misal dari PakemPluginManager)
    #[cfg(any(feature = "wasm", feature = "indonesian-script"))]
    pub fn with_plugin_runner(mut self, runner: Arc<dyn BladePluginRunner>) -> Self {
        self.plugin_runner = runner;
        self
    }

    /// Daftarkan alias filter Blade kustom yang mengarah ke plugin WASM tertentu
    #[cfg(feature = "wasm")]
    pub fn register_wasm_filter(&mut self, alias: &str, plugin_name: &str, func_name: &str) {
        self.wasm_filters.insert(alias.to_string(), (plugin_name.to_string(), func_name.to_string()));
    }



    pub fn reload_templates(&mut self, views_path: &str) {
        self.templates.clear();
        if Path::new(views_path).is_dir() {
            Self::collect_templates(views_path, "", &mut self.templates);
        }
    }

    fn collect_templates(base_path: &str, prefix: &str, out: &mut HashMap<String, String>) {
        let path = if prefix.is_empty() {
            base_path.to_string()
        } else {
            format!("{}/{}", base_path, prefix)
        };

        if let Ok(entries) = fs::read_dir(&path) {
            for entry in entries.flatten() {
                let file_path = entry.path();
                let file_name = entry.file_name().into_string().unwrap_or_default();

                if file_path.is_dir() {
                    let new_prefix = if prefix.is_empty() {
                        file_name
                    } else {
                        format!("{}/{}", prefix, file_name)
                    };
                    Self::collect_templates(base_path, &new_prefix, out);
                } else if file_name.ends_with(".blade.rs")
                    || file_name.ends_with(".blade")
                    || file_name.ends_with(".html")
                {
                    match fs::read_to_string(&file_path) {
                        Ok(content) => {
                            let template_name = if prefix.is_empty() {
                                file_name.clone()
                            } else {
                                format!("{}/{}", prefix, file_name)
                            };
                            let normalized = template_name.replace('\\', "/");
                            out.insert(normalized.clone(), content.clone());

                            if let Some(without_ext) = normalized
                                .strip_suffix(".blade.rs")
                                .or_else(|| normalized.strip_suffix(".blade"))
                                .or_else(|| normalized.strip_suffix(".html"))
                            {
                                out.insert(without_ext.to_string(), content.clone());
                                out.insert(without_ext.replace('/', "."), content.clone());
                            }
                        }
                        Err(e) => {
                            eprintln!("Failed to read template {:?}: {}", file_path, e);
                        }
                    }
                }
            }
        }
    }

    /// Render template menggunakan nama file atau format dot-notation (misal: "auth.login" atau "layouts/app.blade.rs").
    /// Secara internal menggunakan pipeline Pakem Blade V2 (Lexer -> Parser -> AST -> Renderer).
    pub fn render(&self, template_name: &str, context: &BladeContext) -> String {
        match renderer::render_named_v2(self, template_name, context) {
            Ok(html) => html,
            Err(e) if e.kind == lexer::BladeErrorKind::TemplateNotFound => {
                let keys = self.templates.keys().cloned().collect::<Vec<_>>();
                format!(
                    "Template error: Template '{}' not found. Available templates: {:?}",
                    template_name, keys
                )
            }
            Err(e) => format!("<!-- Blade Error: {} -->", e),
        }
    }

    /// Render string template secara langsung tanpa membaca file menggunakan pipeline Pakem Blade V2.
    pub fn render_string(&self, content: &str, context: &BladeContext) -> String {
        match renderer::render_source_v2(self, content, context) {
            Ok(html) => html,
            Err(e) => format!("<!-- Blade Error: {} -->", e),
        }
    }

    /// Render template menggunakan pipeline Pakem Blade V2 (Lexer -> Parser -> AST -> Renderer).
    pub fn render_v2(
        &self,
        template_name: &str,
        context: &BladeContext,
    ) -> Result<String, lexer::BladeError> {
        renderer::render_named_v2(self, template_name, context)
    }

    /// Render string template secara langsung menggunakan pipeline Pakem Blade V2.
    pub fn render_string_v2(
        &self,
        content: &str,
        context: &BladeContext,
    ) -> Result<String, lexer::BladeError> {
        renderer::render_source_v2(self, content, context)
    }

    /// Render template bernama menggunakan [`cache::TemplateCache`] tanpa lex/parse ulang pada cache hit.
    pub fn render_cached_v2(
        &self,
        template_name: &str,
        cache: &cache::TemplateCache,
        context: &BladeContext,
    ) -> Result<String, lexer::BladeError> {
        renderer::render_cached_v2(self, template_name, cache, context)
    }

    pub fn eval_expr_with_filters(&self, expr: &str, context: &BladeContext) -> String {
        self.eval_expr_with_filters_lookup(expr, context, context)
    }

    /// Memecah ekspresi filter berdasarkan `|` yang quote-aware dan tidak memotong operator `||`.
    fn split_filter_pipes(expr: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let bytes = expr.as_bytes();
        let mut start = 0;
        let mut i = 0;
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut paren_depth: usize = 0;

        while i < bytes.len() {
            let b = bytes[i];
            if escaped {
                escaped = false;
                i += 1;
                continue;
            }
            if (in_single || in_double) && b == b'\\' {
                escaped = true;
                i += 1;
                continue;
            }
            if !in_double && b == b'\'' {
                in_single = !in_single;
                i += 1;
                continue;
            }
            if !in_single && b == b'"' {
                in_double = !in_double;
                i += 1;
                continue;
            }
            if !in_single && !in_double {
                if b == b'(' {
                    paren_depth += 1;
                } else if b == b')' {
                    paren_depth = paren_depth.saturating_sub(1);
                } else if b == b'|' && paren_depth == 0 {
                    // Lewati operator logika '||' agar tidak dianggap pemisah filter
                    if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                        i += 2;
                        continue;
                    }
                    parts.push(&expr[start..i]);
                    start = i + 1;
                }
            }
            i += 1;
        }
        parts.push(&expr[start..]);
        parts
    }

    pub(crate) fn eval_expr_with_filters_lookup<L: ValueLookup + ?Sized>(
        &self,
        expr: &str,
        context: &BladeContext,
        lookup: &L,
    ) -> String {
        let expr = expr.trim();
        if !expr.contains('|') {
            if let Some(res) = self.try_call_custom_function(expr, context, lookup) {
                return res;
            }
            return context.eval_val_with(lookup, expr);
        }

        let parts = Self::split_filter_pipes(expr);
        if parts.len() == 1 {
            if let Some(res) = self.try_call_custom_function(expr, context, lookup) {
                return res;
            }
            return context.eval_val_with(lookup, expr);
        }

        let base_raw = parts[0];
        let mut current_val = if let Some(res) = self.try_call_custom_function(base_raw.trim(), context, lookup) {
            res
        } else {
            context.eval_val_with(lookup, base_raw)
        };

        for segment in &parts[1..] {
            let seg = segment.trim();
            if seg.is_empty() {
                continue;
            }

            // Parsing filter name dan parameter opsional:
            // Format 1 (colon style): filter_name: arg1, arg2
            // Format 2 (paren style): filter_name(arg1, arg2)
            let (filter_name, owned_args): (&str, Vec<String>) = if let Some(colon_idx) = seg.find(':') {
                let name = seg[..colon_idx].trim();
                let raw_args = &seg[colon_idx + 1..];
                let args_vec = BladeContext::split_arguments(raw_args)
                    .into_iter()
                    .map(|a| a.trim().to_string())
                    .collect();
                (name, args_vec)
            } else if let Some(paren_idx) = seg.find('(') {
                let name = seg[..paren_idx].trim();
                let end_paren = seg.rfind(')').unwrap_or(seg.len());
                let raw_args = &seg[paren_idx + 1..end_paren];
                let args_vec = BladeContext::split_arguments(raw_args)
                    .into_iter()
                    .map(|a| a.trim().to_string())
                    .collect();
                (name, args_vec)
            } else {
                (seg, Vec::new())
            };

            if filter_name == "default" {
                // `false` ("false") dan `0` ("0") dipertahankan; hanya missing/null/"" yang memakai fallback
                if current_val.is_empty() {
                    if let Some(fallback_expr) = owned_args.first() {
                        current_val = context.eval_val_with(lookup, fallback_expr.trim());
                    }
                }
                continue;
            }

            let args: Vec<&str> = owned_args.iter().map(|s| s.as_str()).collect();
            current_val = self.apply_filter(filter_name, &args, &current_val);
        }

        current_val
    }

    fn try_call_custom_function<L: ValueLookup + ?Sized>(
        &self,
        expr: &str,
        context: &BladeContext,
        lookup: &L,
    ) -> Option<String> {
        if !expr.ends_with(')') {
            return None;
        }
        let open = expr.find('(')?;
        let name = expr[..open].trim();
        let inner = expr[open + 1..expr.len() - 1].trim();

        if name == "htmlspecialchars_decode" {
            let arg_val = if let Some(val) = lookup.lookup_val(inner) {
                match val.as_ref() {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            } else {
                context.eval_val_with(lookup, inner)
            };
            return Some(crate::safe_html::htmlspecialchars_decode(&arg_val));
        }

        if self.functions.is_empty() {
            return None;
        }
        let func = self.functions.get(name)?;
        let mut args = Vec::new();
        if !inner.is_empty() {
            for raw_arg in BladeContext::split_arguments(inner) {
                let a = raw_arg.trim();
                if let Some(val) = lookup.lookup_val(a) {
                    args.push(val.into_owned());
                } else {
                    let s = context.eval_val_with(lookup, a);
                    if let Ok(n) = s.parse::<i64>() {
                        args.push(Value::Number(n.into()));
                    } else if s == "true" {
                        args.push(Value::Bool(true));
                    } else if s == "false" {
                        args.push(Value::Bool(false));
                    } else {
                        args.push(Value::String(s));
                    }
                }
            }
        }
        func(&args).ok()
    }

    /// Terapkan filter pada nilai string (Native Rust Filters + WASM Sandbox Fallback)
    fn apply_filter(&self, filter_name: &str, args: &[&str], input: &str) -> String {
        match filter_name {
            "htmlspecialchars_decode" => crate::safe_html::htmlspecialchars_decode(input),
            // Native Filter: Format Mata Uang Rupiah
            "rupiah" | "formatRupiah" => Self::format_rupiah(input),

            // Native Filter: URL Slug Generator
            "slug" => Self::slug(input),

            // Native Filter: Huruf Besar (Uppercase)
            "upper" | "uppercase" => input.to_uppercase(),

            // Native Filter: Huruf Kecil (Lowercase)
            "lower" | "lowercase" => input.to_lowercase(),

            // Native Filter: Kapitalisasi Kata
            "capitalize" | "title" => {
                let mut c = input.chars();
                match c.next() {
                    None => String::new(),
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                }
            }

            // Native Filter: Pangkas Spasi
            "trim" => input.trim().to_string(),

            // Native Filter: Pemotongan Teks (limit: 50 atau potong: 50)
            "limit" | "potong" => {
                let max_len = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(100);
                if input.chars().count() > max_len {
                    let truncated: String = input.chars().take(max_len).collect();
                    format!("{}...", truncated)
                } else {
                    input.to_string()
                }
            }

            // Native Filter: Balik Karakter
            "reverse" | "balik" => input.chars().rev().collect(),

            // Native Filter: Inisial Huruf Pertama
            "initial" | "inisial" => {
                input.trim().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()
            }

            // Native Filter: Pemotongan String Substring
            "substr" | "substring" => {
                let start = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(0);
                let len = args.get(1).and_then(|a| a.parse::<usize>().ok());
                let chars: Vec<char> = input.chars().collect();
                if start >= chars.len() {
                    String::new()
                } else if let Some(l) = len {
                    chars.into_iter().skip(start).take(l).collect()
                } else {
                    chars.into_iter().skip(start).collect()
                }
            }

            // WASM Sandbox Fallback: Delegasikan ke WebAssembly Plugin
            #[cfg(feature = "wasm")]
            custom_filter => {
                // 1. Cek pemetaan alias filter terdaftar
                if let Some((plugin_name, func_name)) = self.wasm_filters.get(custom_filter) {
                    if let Ok(res) = self.plugin_runner.call_filter(plugin_name, func_name, input) {
                        return res;
                    }
                }

                // 2. Cek apakah ada modul plugin dengan nama filter itu sendiri
                if let Ok(res) = self.plugin_runner.call_filter(custom_filter, "transform", input) {
                    return res;
                }
                if let Ok(res) = self.plugin_runner.call_filter(custom_filter, custom_filter, input) {
                    return res;
                }

                // Jika filter tidak ditemukan, kembalikan teks asli dengan aman tanpa panic
                input.to_string()
            }
            #[cfg(not(feature = "wasm"))]
            _ => input.to_string(),
        }
    }

    /// Helper Native: Format angka ke format mata uang Rupiah
    pub fn format_rupiah(input: &str) -> String {
        let clean = input.trim().replace(',', "");
        if let Ok(num) = clean.parse::<f64>() {
            let int_part = num.trunc() as i64;
            let s = int_part.abs().to_string();
            let mut formatted = String::new();
            let mut count = 0;
            for c in s.chars().rev() {
                if count > 0 && count % 3 == 0 {
                    formatted.push('.');
                }
                formatted.push(c);
                count += 1;
            }
            let reversed: String = formatted.chars().rev().collect();
            if int_part < 0 {
                format!("-Rp {}", reversed)
            } else {
                format!("Rp {}", reversed)
            }
        } else {
            format!("Rp {}", input)
        }
    }

    /// Helper Native: Mengubah teks menjadi slug URL (contoh: "Halo Dunia!" -> "halo-dunia")
    pub fn slug(input: &str) -> String {
        let mut result = String::new();
        let mut last_was_dash = false;
        for c in input.chars() {
            if c.is_alphanumeric() {
                result.push(c.to_ascii_lowercase());
                last_was_dash = false;
            } else if !last_was_dash && !result.is_empty() {
                result.push('-');
                last_was_dash = true;
            }
        }
        if result.ends_with('-') {
            result.pop();
        }
        result
    }


    /// Normalisasi sintaks kondisional Blade menjadi format `@if` standar
    #[cfg(feature = "production-shield")]
    pub fn production_shield_html() -> &'static str {
        r#"<style id="_pakem_shield_css">
html,body{-webkit-user-select:none!important;-moz-user-select:none!important;-ms-user-select:none!important;user-select:none!important;-webkit-touch-callout:none!important}
img{pointer-events:none!important;-webkit-user-drag:none!important}
</style>
<script id="_pakem_shield_js">
(function(){
document.addEventListener("contextmenu",function(e){e.preventDefault();return false;});
document.addEventListener("keydown",function(e){
if(e.keyCode===123||(e.ctrlKey&&e.keyCode===85)||(e.ctrlKey&&e.keyCode===83)||(e.ctrlKey&&e.shiftKey&&(e.keyCode===73||e.keyCode===74||e.keyCode===67||e.keyCode===75))){
e.preventDefault();e.stopPropagation();return false;
}
});
setInterval(function(){(function(){return false;}["constructor"]("debugger")());},100);
var _dt=false;
setInterval(function(){
if((window.outerWidth-window.innerWidth>160)||(window.outerHeight-window.innerHeight>160)){
if(!_dt){_dt=true;document.body.innerHTML='<div style="display:flex;justify-content:center;align-items:center;height:100vh;background:#0f172a;color:#ef4444;font-family:sans-serif;font-size:24px;font-weight:700;">Akses Terproteksi (DevTools Dinonaktifkan)</div>';}
}
},500);
})();
</script>"#
    }

    /// Potong komentar JS satu baris (`// ...`) yang berada di luar string/URL agar aman saat one-line minify
    fn strip_inline_js_comment(line: &str) -> &str {
        let bytes = line.as_bytes();
        let mut in_single = false;
        let mut in_double = false;
        let mut in_backtick = false;
        let mut escaped = false;
        let mut i = 0;
        while i + 1 < bytes.len() {
            let b = bytes[i];
            if escaped {
                escaped = false;
                i += 1;
                continue;
            }
            if b == b'\\' && (in_single || in_double || in_backtick) {
                escaped = true;
                i += 1;
                continue;
            }
            if b == b'\'' && !in_double && !in_backtick {
                in_single = !in_single;
            } else if b == b'"' && !in_single && !in_backtick {
                in_double = !in_double;
            } else if b == b'`' && !in_single && !in_double {
                in_backtick = !in_backtick;
            } else if !in_single && !in_double && !in_backtick && b == b'/' && bytes[i + 1] == b'/' {
                if i == 0 || bytes[i - 1] != b':' {
                    return line[..i].trim_end();
                }
            }
            i += 1;
        }
        line
    }

    /// Helper minifikasi dokumen HTML (menghilangkan baris kosong, komentar, dan memadatkan whitespace menjadi 1 baris)
    pub fn minify_html(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut prev_space = false;
        for line in input.lines() {
            let trimmed = Self::strip_inline_js_comment(line.trim());
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
                continue;
            }
            if !out.is_empty() && !prev_space {
                out.push(' ');
            }
            out.push_str(trimmed);
            prev_space = trimmed.ends_with('>') || trimmed.ends_with(';');
        }
        out
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_blade_extends_and_yield() {
        let mut engine = BladeEngine::empty();
        engine.templates.insert("layouts/app.blade.rs".to_string(), "<html><title>@yield('title', 'Default Title')</title><body>@yield('content')</body></html>".to_string());
        engine.templates.insert("home.blade.rs".to_string(), "@extends('layouts.app')\n@section('title', 'Halaman Utama')\n@section('content')<h1>Halo {{ $name }}</h1>@endsection".to_string());

        let mut ctx = BladeContext::new();
        ctx.insert("name", "Pakem Pure Blade");

        let html = engine.render("home", &ctx);
        assert!(html.contains("<title>Halaman Utama</title>"));
        assert!(html.contains("<h1>Halo Pakem Pure Blade</h1>"));
    }

    #[test]
    fn test_blade_conditionals_nested() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        @if ($isAdmin)
            <h1>Halo Admin</h1>
            @if ($role == 'superadmin')
                <span>Full Access</span>
            @else
                <span>Normal Admin</span>
            @endif
        @else
            <h1>Halo Tamu</h1>
        @endif
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("isAdmin", true);
        ctx.insert("role", "superadmin");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Halo Admin"));
        assert!(html.contains("Full Access"));
        assert!(!html.contains("Halo Tamu"));
    }

    #[test]
    fn test_blade_foreach_and_loop_variable() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        <ul>
        @foreach ($users as $user)
            <li>{{ $loop.iteration }}. {{ $user.name }} (first: {{ $loop.first }})</li>
        @endforeach
        </ul>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("users", json!([
            {"name": "Alice"},
            {"name": "Bob"}
        ]));

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("1. Alice (first: true)"));
        assert!(html.contains("2. Bob (first: false)"));
    }

    #[test]
    fn test_blade_forelse_empty() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        @forelse ($items as $item)
            <p>{{ $item }}</p>
        @empty
            <p class="empty">Tidak ada item</p>
        @endforelse
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("items", json!([]));

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Tidak ada item"));
    }

    #[test]
    fn test_blade_auth_guest() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        @auth
            <p>Welcome back, {{ $email }}</p>
        @else
            <a href="/login">Login</a>
        @endauth
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("user_id", 1);
        ctx.insert("email", "admin@pakem.my.id");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Welcome back, admin@pakem.my.id"));
        assert!(!html.contains("Login"));
    }

    #[test]
    fn test_blade_attribute_helpers() {
        let engine = BladeEngine::empty();

        let tmpl = r#"<input type="checkbox" @checked($isActive)> <button @class(['btn', 'btn-primary' => $isPrimary, 'hidden' => $isHidden])>Kirim</button>"#;

        let mut ctx = BladeContext::new();
        ctx.insert("isActive", true);
        ctx.insert("isPrimary", true);
        ctx.insert("isHidden", false);

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("checked"));
        assert!(html.contains("class=\"btn btn-primary\""));
    }

    #[test]
    fn test_blade_null_coalescing() {
        let engine = BladeEngine::empty();

        let tmpl = r#"<p>{{ $username ?? 'Pengguna Anonim' }}</p>"#;
        let ctx = BladeContext::new();

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Pengguna Anonim"));
    }

    #[test]
    fn test_blade_switch_case() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        @switch ($status)
            @case ('pending')
                <span>Menunggu Konfirmasi</span>
                @break
            @case ('active')
                <span>Akun Aktif</span>
                @break
            @default
                <span>Status Tidak Dikenal</span>
        @endswitch
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("status", "active");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Akun Aktif"));
        assert!(!html.contains("Menunggu Konfirmasi"));
    }

    #[test]
    fn test_blade_for_loop() {
        let engine = BladeEngine::empty();

        let tmpl = r#"@for ($i in 1..4)<span>{{ $i }}</span>@endfor"#;
        let ctx = BladeContext::new();

        let html = engine.render_string(tmpl, &ctx);
        assert_eq!(html, "<span>1</span><span>2</span><span>3</span>");
    }

    #[test]
    fn test_blade_dot_notation() {
        let engine = BladeEngine::empty();

        let tmpl = r#"<p>{{ $user.profile.address.city }}</p>"#;
        let mut ctx = BladeContext::new();
        ctx.insert("user", json!({
            "profile": {
                "address": {
                    "city": "Bandung"
                }
            }
        }));

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Bandung"));
    }

    #[test]
    fn test_blade_native_and_chained_filters() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        <p>Harga: {{ $harga | rupiah }}</p>
        <p>Slug: {{ $judul | slug }}</p>
        <p>Rantai: {{ $judul | slug | uppercase }}</p>
        <p>Potong: {{ $deskripsi | limit: 10 }}</p>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("harga", 150000);
        ctx.insert("judul", "Pakem Web Framework Rust!");
        ctx.insert("deskripsi", "Ini adalah deskripsi yang sangat panjang sekali");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("<p>Harga: Rp 150.000</p>"));
        assert!(html.contains("<p>Slug: pakem-web-framework-rust</p>"));
        assert!(html.contains("<p>Rantai: PAKEM-WEB-FRAMEWORK-RUST</p>"));
        assert!(html.contains("<p>Potong: Ini adalah...</p>"));
    }

    #[cfg(feature = "wasm")]
    #[test]
    fn test_blade_wasm_filter_pipeline() {
        struct TestPluginRunner;
        impl BladePluginRunner for TestPluginRunner {
            fn call_filter(&self, plugin_name: &str, func_name: &str, arg: &str) -> Result<String, String> {
                if plugin_name == "filter_sensor" && func_name == "sensor" {
                    return Ok(arg.replace("xxxx", "****"));
                }
                if plugin_name == "text_tool" && func_name == "kapital" {
                    return Ok(arg.to_uppercase());
                }
                Ok(arg.to_string())
            }

            fn eval_is_script(&self, script_path: &str, func_name: &str, args: &[Value]) -> Result<Value, String> {
                if script_path == "promo.is" && func_name == "hitung_promo" {
                    if let Some(total) = args.get(0).and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64))) {
                        return Ok(serde_json::json!(total * 0.50));
                    }
                }
                Ok(serde_json::json!(0))
            }
        }

        let mut engine = BladeEngine::empty().with_plugin_runner(Arc::new(TestPluginRunner));
        engine.register_wasm_filter("sensor", "filter_sensor", "sensor");

        let tmpl = r#"<p>Komentar: {{ $pesan | sensor }}</p>"#;
        let mut ctx = BladeContext::new();
        ctx.insert("pesan", "teks rahasia xxxx");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("<p>Komentar: teks rahasia ****</p>"));
    }

    #[cfg(feature = "wasm")]
    #[test]
    fn test_blade_wasm_directive() {
        struct TestPluginRunner;
        impl BladePluginRunner for TestPluginRunner {
            fn call_filter(&self, plugin_name: &str, func_name: &str, arg: &str) -> Result<String, String> {
                if plugin_name == "text_tool" && func_name == "kapital" {
                    return Ok(arg.to_uppercase());
                }
                Ok(arg.to_string())
            }
        }

        let engine = BladeEngine::empty().with_plugin_runner(Arc::new(TestPluginRunner));

        let tmpl = r#"<div>Hasil: @wasm('text_tool', 'kapital', $nama)</div>"#;
        let mut ctx = BladeContext::new();
        ctx.insert("nama", "canting hybrid");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("<div>Hasil: CANTING HYBRID</div>"));
    }

    #[cfg(feature = "indonesian-script")]
    #[test]
    fn test_blade_eval_is_directive() {
        struct TestPluginRunner;
        impl BladePluginRunner for TestPluginRunner {
            fn eval_is_script(&self, script_path: &str, func_name: &str, args: &[Value]) -> Result<Value, String> {
                if script_path == "promo.is" && func_name == "hitung_promo" {
                    if let Some(total) = args.get(0).and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64))) {
                        return Ok(serde_json::json!(total * 0.50));
                    }
                }
                Ok(serde_json::json!(0))
            }
        }

        let engine = BladeEngine::empty().with_plugin_runner(Arc::new(TestPluginRunner));

        let tmpl = r#"<span>Hemat: Rp @eval_is('promo.is', 'hitung_promo', $total, 'DISKON50')</span>"#;
        let mut ctx = BladeContext::new();
        ctx.insert("total", 100000);

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("<span>Hemat: Rp 50000</span>"));
    }

    #[test]
    fn test_blade_form_validation_and_helpers() {
        let engine = BladeEngine::empty();

        let tmpl = r#"
        <form method="POST" action="/register">
            @csrf
            <input type="email" name="email" value="{{ old('email', 'guest@example.com') }}">
            @error('email')
                <span class="error-msg">{{ $message }}</span>
            @enderror

            <input type="password" name="password">
            @error('password')
                <span class="error-msg">{{ $message }}</span>
            @enderror

            <input type="text" name="phone" value="{{ old('phone', '0812000000') }}">

            <link rel="stylesheet" href="{{ asset('css/custom.css') }}">

            @if(error('email'))
                <div class="alert alert-danger">Ada error pada input email!</div>
            @endif

            @if(anyErrors)
                <div class="summary">Formulir memiliki error validasi.</div>
            @endif
        </form>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("csrf_token", "sec-token-123");

        // Suntikkan errors dan old input persis seperti yang dilakukan ViewEngine::render_with_session
        let errors_json = serde_json::json!({
            "email": "Email ini sudah digunakan oleh akun lain."
        });
        ctx.insert("errors", errors_json);

        let old_json = serde_json::json!({
            "email": "salim@example.com"
        });
        ctx.insert("old", old_json);

        let html = engine.render_string(tmpl, &ctx);

        // 1. Verifikasi old() mengambil nilai lama
        assert!(html.contains("value=\"salim@example.com\""));
        // 2. Verifikasi old() fallback ke default jika field tidak ada di old input
        assert!(html.contains("value=\"0812000000\""));
        // 3. Verifikasi @error('email') merender $message
        assert!(html.contains("<span class=\"error-msg\">Email ini sudah digunakan oleh akun lain.</span>"));
        // 4. Verifikasi @error('password') yang tidak ada error TIDAK dirender
        assert!(!html.contains("@error('password')"));
        assert!(!html.contains("@enderror"));
        // 5. Verifikasi asset() helper
        assert!(html.contains("href=\"/css/custom.css\""));
        // 6. Verifikasi error('email') dan anyErrors di @if
        assert!(html.contains("Ada error pada input email!"));
        assert!(html.contains("Formulir memiliki error validasi."));
        // 7. Verifikasi @csrf terisi
        assert!(html.contains("value=\"sec-token-123\""));
    }

    #[test]
    fn test_blade_asset_concatenation() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            <img src="{{ asset('img/gege/logogegefun.avif') }}">
            <img src="{{ asset('storage/images/meals/' . $meal.image) }}">
            <img src="{{ asset('storage/images/' . $folder . '/' . $filename) }}">
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("meal", serde_json::json!({ "image": "meals_123.jpg" }));
        ctx.insert("folder", "event");
        ctx.insert("filename", "party.png");

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("src=\"/img/gege/logogegefun.avif\""));
        assert!(html.contains("src=\"/storage/images/meals/meals_123.jpg\""));
        assert!(html.contains("src=\"/storage/images/event/party.png\""));
    }

    #[test]
    fn test_blade_stack_and_push() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            <head>
                @stack('css')
            </head>
            <body>
                @push('scripts')
                    <script src="/js/app.js"></script>
                @endpush

                @prepend('scripts')
                    <script src="/js/jquery.js"></script>
                @endprepend

                @stack('scripts')
            </body>
        "#;

        let ctx = BladeContext::new();
        let html = engine.render_string(tmpl, &ctx);

        // 1. @stack('css') yang kosong harus bersih (tidak tampil teks @stack('css'))
        assert!(!html.contains("@stack('css')"));
        assert!(!html.contains("@stack"));

        // 2. @prepend harus muncul sebelum @push
        let jquery_pos = html.find("jquery.js").unwrap();
        let app_pos = html.find("app.js").unwrap();
        assert!(jquery_pos < app_pos);

        // 3. Teks direktif @push, @prepend, dan @stack tidak boleh ada di HTML output
        assert!(!html.contains("@push"));
        assert!(!html.contains("@prepend"));
        assert!(!html.contains("@endpush"));
        assert!(!html.contains("@endprepend"));
    }

    #[test]
    fn test_blade_helpers_and_count() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            @if(isset($funEvent) && count($funEvent) > 0)
                <div class="events">Ada {{ count($funEvent) }} event</div>
            @else
                <div class="no-events">Belum ada event</div>
            @endif

            @if($categories.count() > 0)
                <div class="cats">Ada {{ $categories.count() }} kategori</div>
            @endif

            <a href="{{ route('funDetail', ['slug' => $event.slug]) }}">{{ strtoupper($event.title) }}</a>
            <a href="{{ route('gegeNewsDetail', $art.slug) }}">Baca Berita</a>
            <span>{{ date('d F Y', strtotime($event.date_end)) }}</span>
            <span>{{ tanggalOnly($event.date_start) }}</span>
            <span>Rp {{ uang($order.grand_total) }}</span>
            <span>Jam: {{ substr($event.time_start, 0, 5) }}</span>
            <p>{{ __('Delete Account') }}</p>
            <div>Sisa: {{ number_format(($event.quota ?? 0) - ($event.booked ?? 0)) }}</div>
            <span>First: {{ $items.first()->title }}</span>
            <span>Bracket: {{ $meta['author'] }}</span>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("funEvent", json!([
            {"title": "Konser Musik Tepi Sungai", "slug": "konser-musik"}
        ]));
        ctx.insert("categories", json!([
            {"id": 1, "name": "Event"},
            {"id": 2, "name": "Promo"}
        ]));
        ctx.insert("event", json!({
            "title": "live music akustik",
            "slug": "live-music",
            "date_start": "2024-05-20",
            "date_end": "2024-12-31",
            "time_start": "19:00:00",
            "quota": 100,
            "booked": 15
        }));
        ctx.insert("art", json!({ "slug": "berita-terbaru" }));
        ctx.insert("order", json!({ "grand_total": 150000 }));
        ctx.insert("items", json!([
            {"title": "Item Pertama"}
        ]));
        ctx.insert("meta", json!({ "author": "Pakem Admin" }));

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Ada 1 event"));
        assert!(!html.contains("Belum ada event"));
        assert!(html.contains("Ada 2 kategori"));
        assert!(html.contains("href=\"/funDetail/live-music\""));
        assert!(html.contains("LIVE MUSIC AKUSTIK"));
        assert!(html.contains("href=\"/gegeNewsDetail/berita-terbaru\""));
        assert!(html.contains("31 December 2024"));
        assert!(html.contains("20 Mei 2024"));
        assert!(html.contains("Rp 150.000"));
        assert!(html.contains("Jam: 19:00"));
        assert!(html.contains("<p>Delete Account</p>"));
        assert!(html.contains("Sisa: 85"));
        assert!(html.contains("First: Item Pertama"));
        assert!(html.contains("Bracket: Pakem Admin"));
    }

    #[test]
    fn test_blade_include_with_parameters() {
        let mut engine = BladeEngine::empty();
        engine.templates.insert(
            "partials/badge.blade.rs".to_string(),
            r#"<span class="badge {{ $type }}">{{ $label }} ({{ $count }})</span>"#.to_string(),
        );

        let tmpl = r#"
            <div>
                @include('partials.badge', ['type' => 'success', 'label' => 'Aktif', 'count' => 10])
                @include('partials.badge', ['type' => $badgeType, 'label' => $badgeLabel, 'count' => $badgeCount])
                @includeWhen(true, 'partials.badge', ['type' => 'info', 'label' => 'Pending', 'count' => 1])
                @includeUnless(false, 'partials.badge', ['type' => 'warning', 'label' => 'Warning', 'count' => 0])
            </div>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("badgeType", "danger");
        ctx.insert("badgeLabel", "Nonaktif");
        ctx.insert("badgeCount", 5);

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("class=\"badge success\""));
        assert!(html.contains("Aktif (10)"));
        assert!(html.contains("class=\"badge danger\""));
        assert!(html.contains("Nonaktif (5)"));
        assert!(html.contains("Pending (1)"));
        assert!(html.contains("Warning (0)"));
    }

    #[test]
    fn test_blade_components() {
        let mut engine = BladeEngine::empty();
        engine.templates.insert(
            "components/alert.blade.rs".to_string(),
            r#"<div class="alert alert-{{ $type }}"><h4>{{ $title }}</h4><p>{{ $slot }}</p></div>"#.to_string(),
        );
        engine.templates.insert(
            "components/card.blade.rs".to_string(),
            r#"<div class="card"><div class="card-header">{{ $header }}</div><div class="card-body">{{ $slot }}</div></div>"#.to_string(),
        );

        let tmpl = r#"
            <x-alert type="danger" title="Peringatan!">Terjadi kesalahan sistem.</x-alert>
            <x-card>
                <x-slot:header>Judul Kartu</x-slot>
                Konten isi kartu di sini
            </x-card>
        "#;

        let ctx = BladeContext::new();
        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("class=\"alert alert-danger\""));
        assert!(html.contains("<h4>Peringatan!</h4>"));
        assert!(html.contains("<p>Terjadi kesalahan sistem.</p>"));
        assert!(html.contains("<div class=\"card-header\">Judul Kartu</div>"));
        assert!(html.contains("<div class=\"card-body\">Konten isi kartu di sini</div>"));
    }

    #[test]
    fn test_blade_vite_and_mix() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            @vite(['resources/css/app.css', 'resources/js/app.js'])
            <script src="{{ mix('js/vendor.js') }}"></script>
        "#;

        let ctx = BladeContext::new();
        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("<link rel=\"stylesheet\" href=\"/css/app.css\">"));
        assert!(html.contains("<script type=\"module\" src=\"/js/app.js\"></script>"));
        assert!(html.contains("src=\"/js/vendor.js\""));
    }

    #[cfg(feature = "production-shield")]
    #[test]
    fn test_blade_production_shield_and_minify() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            <!DOCTYPE html>
            <html>
                <head><title>Test</title></head>
                <body>
                    <h1>Rahasia Dagang</h1>
                    @productionShield
                </body>
            </html>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("__minify_html", true);

        let html = engine.render_string(tmpl, &ctx);
        // Memastikan CSS dan JS shield disuntikkan
        assert!(html.contains("_pakem_shield_css"));
        assert!(html.contains("_pakem_shield_js"));
        assert!(html.contains("contextmenu"));
        assert!(html.contains("user-select:none!important"));
        assert!(html.contains("debugger"));

        // Memastikan HTML diminifikasi (tidak ada multiple newline kosong berurutan)
        assert!(!html.contains("\n\n"));
    }

    #[test]
    fn test_blade_new_helpers() {
        let engine = BladeEngine::empty();
        let tmpl = r#"
            <p>{{ Str::limit($longText, 10) }}</p>
            <p>{{ Str::slug('Judul Artikel Keren') }}</p>
            <p>Active: {{ request()->is('admin*') ? 'YES' : 'NO' }}</p>
            <p>User: {{ auth()->user()->name }}</p>
            <p>Flash: {{ session('success', 'Tidak ada pesan') }}</p>
        "#;

        let mut ctx = BladeContext::new();
        ctx.insert("longText", "Ini adalah teks yang sangat panjang sekali");
        ctx.insert("request_path", "/admin/users");
        ctx.insert("user", json!({ "id": 1, "name": "Super Admin" }));
        ctx.insert("session", json!({ "success": "Data berhasil disimpan!" }));

        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("Ini adalah..."));
        assert!(html.contains("judul-artikel-keren"));
        assert!(html.contains("Active: YES"));
        assert!(html.contains("User: Super Admin"));
        assert!(html.contains("Flash: Data berhasil disimpan!"));
    }

    #[test]
    fn test_blade_utf8_emoji_in_ternary_and_expressions() {
        let engine = BladeEngine::new();
        let tmpl = r#"{{ '🎉'? 'ok' : 'no' }} | {{ $ok ? '✅ Aktif' : '❌ Nonaktif' }} | {{ $empty ?? '🚀 Default' }}"#;
        let mut ctx = BladeContext::new();
        ctx.insert("ok", true);
        let html = engine.render_string(tmpl, &ctx);
        assert!(html.contains("ok"));
        assert!(html.contains("✅ Aktif"));
        assert!(html.contains("🚀 Default"));
    }
}


