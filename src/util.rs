/// Sanitize text for safe terminal display (strip controls / escapes).
pub fn sanitize_text(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect::<String>()
        .replace('\n', " ")
}

pub fn validate_shared_filename(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("filename must not be empty".into());
    }
    if name.len() > 255 {
        return Err("filename too long".into());
    }
    if name == "." || name == ".." {
        return Err("invalid filename".into());
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("filename must not contain path separators".into());
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("filename contains control characters".into());
    }
    // Reject absolute-looking and hidden traversal variants
    if name.starts_with('/') || name.starts_with('\\') {
        return Err("absolute filenames are not allowed".into());
    }
    Ok(name.to_string())
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

pub fn abbreviate_sha256(sha: &str) -> String {
    if sha.len() <= 12 {
        sha.to_string()
    } else {
        format!("{}…", &sha[..12])
    }
}
