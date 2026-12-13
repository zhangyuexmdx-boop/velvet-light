//! Pure command-line and service-mapping parser for semantic process sub-tags.

use std::collections::HashMap;

/// Maximum character length for a semantic process sub-tag.
pub const MAX_SEMANTIC_TAG_CHARS: usize = 24;

/// Cache of semantic sub-tags keyed by `(pid, create_time)` for zero steady-state overhead.
#[derive(Debug, Default)]
pub struct SemanticTagCache {
    entries: HashMap<(u32, i64), Option<String>>,
}

impl SemanticTagCache {
    pub fn get_or_insert_with<F>(&mut self, pid: u32, create_time: i64, compute: F) -> Option<&str>
    where
        F: FnOnce() -> Option<String>,
    {
        self.entries
            .entry((pid, create_time))
            .or_insert_with(compute)
            .as_deref()
    }

    pub fn retain_alive<F>(&mut self, mut is_alive: F)
    where
        F: FnMut(u32, i64) -> bool,
    {
        self.entries
            .retain(|&(pid, create_time), _| is_alive(pid, create_time));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Extracts a concise (<= 24 chars) semantic sub-tag for high-frequency multi-instance processes.
pub fn extract_semantic_tag(
    exe_name: &str,
    cmd_line: Option<&str>,
    service_name: Option<&str>,
) -> Option<String> {
    let base = file_name_from_path(exe_name).to_ascii_lowercase();
    let tag = match base.as_str() {
        "vmmemwsl" | "vmmemwsl.exe" | "wslhost.exe" => Some("WSL".to_owned()),
        "chrome.exe" | "msedge.exe" | "electron.exe" => extract_chromium_tag(cmd_line?),
        "svchost.exe" => extract_svchost_tag(cmd_line, service_name),
        "node.exe" | "bun.exe" | "deno.exe" => extract_js_runtime_tag(&base, cmd_line?),
        "python.exe" | "pythonw.exe" => extract_python_tag(cmd_line?),
        "java.exe" | "javaw.exe" => extract_java_tag(cmd_line?),
        _ => None,
    }?;
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(truncate_tag(trimmed, MAX_SEMANTIC_TAG_CHARS))
    }
}

fn truncate_tag(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let cutoff = s
        .char_indices()
        .nth(max_chars - 1)
        .map_or(s.len(), |(idx, _)| idx);
    let mut out = s[..cutoff].to_owned();
    out.push('…');
    out
}

fn file_name_from_path(path: &str) -> &str {
    let trimmed = path.trim().trim_matches('"');
    trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed)
}

fn tokenize_cmdline(cmd_line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in cmd_line.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(cur);
    }
    tokens
}

fn extract_chromium_tag(cmd_line: &str) -> Option<String> {
    let lower = cmd_line.to_ascii_lowercase();
    let idx = lower.find("--type=")?;
    let rest = &lower[idx + "--type=".len()..];
    let proc_type = rest
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .next()
        .unwrap_or("");
    let label = match proc_type {
        "gpu-process" => "GPU",
        "renderer" => "渲染",
        "utility" => {
            if lower.contains("network.mojom.networkservice") {
                "网络"
            } else if lower.contains("audio.mojom.audioservice") {
                "音频"
            } else if lower.contains("storage.mojom.storageservice") {
                "存储"
            } else {
                "实用工具"
            }
        }
        "ppapi" | "plugin" => "插件",
        "crashpad-handler" => "崩溃报告",
        "extension" => "扩展",
        _ => return None,
    };
    Some(label.to_owned())
}

fn extract_svchost_tag(cmd_line: Option<&str>, service_name: Option<&str>) -> Option<String> {
    if let Some(svc) = service_name.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(svc.to_owned());
    }
    let tokens = tokenize_cmdline(cmd_line?);
    let mut group: Option<String> = None;
    let mut i = 1;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        if (arg.eq_ignore_ascii_case("-s") || arg.eq_ignore_ascii_case("/s"))
            && i + 1 < tokens.len()
        {
            return Some(tokens[i + 1].clone());
        }
        if (arg.eq_ignore_ascii_case("-k") || arg.eq_ignore_ascii_case("/k"))
            && i + 1 < tokens.len()
        {
            group = Some(tokens[i + 1].clone());
            i += 2;
            continue;
        }
        i += 1;
    }
    group
}

fn extract_js_runtime_tag(runtime: &str, cmd_line: &str) -> Option<String> {
    let tokens = tokenize_cmdline(cmd_line);
    if tokens.len() < 2 {
        return None;
    }
    let mut i = 1;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        if arg == "-e" || arg == "--eval" || arg == "-p" || arg == "--print" {
            return Some("eval".to_owned());
        }
        if matches!(
            arg,
            "-r" | "--require" | "--import" | "--loader" | "--env-file" | "--conditions" | "-C"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        if (runtime == "bun.exe" || runtime == "deno.exe")
            && (arg == "run" || arg == "exec" || arg == "x")
            && i + 1 < tokens.len()
        {
            i += 1;
            continue;
        }
        return parse_js_target(arg);
    }
    None
}

fn parse_js_target(target: &str) -> Option<String> {
    let normalized = target.replace('/', "\\");
    let parts: Vec<&str> = normalized.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }

    if let Some(nm_idx) = parts
        .iter()
        .rposition(|p| p.eq_ignore_ascii_case("node_modules"))
    {
        let project = nm_idx
            .checked_sub(1)
            .map(|idx| parts[idx])
            .filter(|p| !p.ends_with(':') && !p.eq_ignore_ascii_case("npm"));
        let after = &parts[nm_idx + 1..];
        let tool = if after.first().is_some_and(|p| *p == ".bin") {
            after.get(1).copied().map(strip_js_ext)
        } else if after.first().is_some_and(|p| p.starts_with('@')) {
            after.get(1).copied().map(normalize_known_js_pkg)
        } else {
            after.first().copied().map(normalize_known_js_pkg)
        };
        if let Some(tool) = tool {
            if let Some(proj) = project
                && matches!(tool, "vite" | "next" | "webpack" | "esbuild" | "rspack")
            {
                return Some(format!("{tool} · {proj}"));
            }
            return Some(tool.to_owned());
        }
    }

    let file = *parts.last()?;
    let lower = file.to_ascii_lowercase();
    if lower.contains("claude") {
        return Some("claude".to_owned());
    }
    Some(file.to_owned())
}

fn strip_js_ext(name: &str) -> &str {
    name.strip_suffix(".cmd")
        .or_else(|| name.strip_suffix(".ps1"))
        .or_else(|| name.strip_suffix(".mjs"))
        .or_else(|| name.strip_suffix(".cjs"))
        .or_else(|| name.strip_suffix(".js"))
        .unwrap_or(name)
}

fn normalize_known_js_pkg(pkg: &str) -> &str {
    match pkg.to_ascii_lowercase().as_str() {
        "claude-code" => "claude",
        "typescript" => "tsc",
        _ => strip_js_ext(pkg),
    }
}

fn extract_python_tag(cmd_line: &str) -> Option<String> {
    let tokens = tokenize_cmdline(cmd_line);
    if tokens.len() < 2 {
        return None;
    }
    let mut i = 1;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        if arg == "-m" && i + 1 < tokens.len() {
            return Some(tokens[i + 1].clone());
        }
        if arg == "-c" {
            return Some("inline".to_owned());
        }
        if arg == "-W" || arg == "-X" {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(file_name_from_path(arg).to_owned());
    }
    None
}

fn extract_java_tag(cmd_line: &str) -> Option<String> {
    let tokens = tokenize_cmdline(cmd_line);
    if tokens.len() < 2 {
        return None;
    }
    let mut i = 1;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        if arg == "-jar" && i + 1 < tokens.len() {
            return Some(file_name_from_path(&tokens[i + 1]).to_owned());
        }
        if (arg == "-m" || arg == "--module") && i + 1 < tokens.len() {
            let module = tokens[i + 1].split('/').next().unwrap_or(&tokens[i + 1]);
            return Some(module.to_owned());
        }
        if matches!(
            arg,
            "-cp" | "-classpath" | "-p" | "--module-path" | "--upgrade-module-path"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') || arg.starts_with('@') {
            i += 1;
            continue;
        }
        let simple = arg.rsplit('.').next().unwrap_or(arg);
        return Some(simple.to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_js_runtime_commands() {
        assert_eq!(
            extract_semantic_tag(
                "node.exe",
                Some(r#""C:\Program Files\nodejs\node.exe" "D:\Project\pulse\node_modules\.bin\vite" --port 5173"#),
                None,
            ).as_deref(),
            Some("vite · pulse")
        );
        assert_eq!(
            extract_semantic_tag(
                "node.exe",
                Some(r#"node.exe D:\app\node_modules\next\dist\bin\next dev"#),
                None,
            )
            .as_deref(),
            Some("next · app")
        );
        assert_eq!(
            extract_semantic_tag(
                "node.exe",
                Some(r#"node.exe "C:\Users\u\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js""#),
                None,
            ).as_deref(),
            Some("claude")
        );
        assert_eq!(
            extract_semantic_tag(
                "node.exe",
                Some(r#"node.exe D:\app\node_modules\typescript\bin\tsc -w"#),
                None,
            )
            .as_deref(),
            Some("tsc")
        );
        assert_eq!(
            extract_semantic_tag("bun.exe", Some("bun.exe run dev"), None).as_deref(),
            Some("dev")
        );
        assert_eq!(
            extract_semantic_tag(
                "deno.exe",
                Some("deno.exe run --allow-net src/server.ts"),
                None,
            )
            .as_deref(),
            Some("server.ts")
        );
    }

    #[test]
    fn parses_python_commands() {
        assert_eq!(
            extract_semantic_tag(
                "python.exe",
                Some(r#"python.exe -m uvicorn main:app --reload"#),
                None,
            )
            .as_deref(),
            Some("uvicorn")
        );
        assert_eq!(
            extract_semantic_tag("python.exe", Some("python.exe -m pytest tests/"), None)
                .as_deref(),
            Some("pytest")
        );
        assert_eq!(
            extract_semantic_tag(
                "pythonw.exe",
                Some(r#"pythonw.exe -u "D:\svc\server.py" --port 8080"#),
                None,
            )
            .as_deref(),
            Some("server.py")
        );
    }

    #[test]
    fn parses_java_commands() {
        assert_eq!(
            extract_semantic_tag(
                "java.exe",
                Some(r#"java.exe -Xmx4G -jar "D:\mc\paper-1.21.jar" nogui"#),
                None,
            )
            .as_deref(),
            Some("paper-1.21.jar")
        );
        assert_eq!(
            extract_semantic_tag(
                "javaw.exe",
                Some(r#"javaw.exe -cp "a.jar;b.jar" com.example.MainServer"#),
                None,
            )
            .as_deref(),
            Some("MainServer")
        );
    }

    #[test]
    fn parses_chromium_svchost_and_wsl() {
        assert_eq!(
            extract_semantic_tag("chrome.exe", Some("chrome.exe --type=gpu-process"), None)
                .as_deref(),
            Some("GPU")
        );
        assert_eq!(
            extract_semantic_tag("msedge.exe", Some("msedge.exe --type=renderer"), None).as_deref(),
            Some("渲染")
        );
        assert_eq!(
            extract_semantic_tag(
                "electron.exe",
                Some("electron.exe --type=utility --utility-sub-type=network.mojom.NetworkService"),
                None,
            )
            .as_deref(),
            Some("网络")
        );
        assert_eq!(
            extract_semantic_tag("chrome.exe", Some("chrome.exe --type=ppapi"), None).as_deref(),
            Some("插件")
        );
        assert_eq!(
            extract_semantic_tag(
                "svchost.exe",
                Some("svchost.exe -k netsvcs -p -s Schedule"),
                None,
            )
            .as_deref(),
            Some("Schedule")
        );
        assert_eq!(
            extract_semantic_tag("svchost.exe", Some("svchost.exe -k LocalService"), None)
                .as_deref(),
            Some("LocalService")
        );
        assert_eq!(
            extract_semantic_tag("vmmemWSL", None, None).as_deref(),
            Some("WSL")
        );
        assert_eq!(
            extract_semantic_tag("wslhost.exe", None, None).as_deref(),
            Some("WSL")
        );
    }

    #[test]
    fn enforces_max_tag_length_and_cache_key_separation() {
        let long_tag = extract_semantic_tag(
            "svchost.exe",
            Some("svchost.exe -k VeryLongServiceGroupNameExceedingTwentyFourCharacters"),
            None,
        )
        .unwrap();
        assert!(long_tag.chars().count() <= MAX_SEMANTIC_TAG_CHARS);
        assert!(long_tag.ends_with('…'));

        let mut cache = SemanticTagCache::default();
        let mut calls = 0;
        let first = cache
            .get_or_insert_with(100, 1000, || {
                calls += 1;
                Some("vite · pulse".to_owned())
            })
            .map(str::to_owned);
        let second = cache
            .get_or_insert_with(100, 1000, || {
                calls += 1;
                Some("should-not-run".to_owned())
            })
            .map(str::to_owned);
        let reused_pid = cache
            .get_or_insert_with(100, 2000, || {
                calls += 1;
                Some("uvicorn".to_owned())
            })
            .map(str::to_owned);

        assert_eq!(calls, 2);
        assert_eq!(first.as_deref(), Some("vite · pulse"));
        assert_eq!(second.as_deref(), Some("vite · pulse"));
        assert_eq!(reused_pid.as_deref(), Some("uvicorn"));
        assert_eq!(cache.len(), 2);

        cache.retain_alive(|pid, ct| pid == 100 && ct == 2000);
        assert_eq!(cache.len(), 1);
    }
}
