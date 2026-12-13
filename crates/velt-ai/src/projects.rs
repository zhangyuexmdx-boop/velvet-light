//! Project attribution for VRAM, CPU and RAM.
//!
//! This is the native port of GPU Radar's grouping rules: a process is named
//! after the work it runs (script path first, then the installed binary, then a
//! plain argument), never after a configuration folder. The rules are pure and
//! deliberately deterministic so both frontends can share the same cases.

use std::collections::BTreeMap;

use velt_core::ProcessSample;

const SCRIPT_EXTENSIONS: &[&str] = &[
    "py", "ipynb", "uproject", "sln", "ps1", "sh", "bash", "js", "mjs", "cjs", "ts", "rb", "pl",
    "jl",
];
const BINARY_EXTENSIONS: &[&str] = &["exe", "com", "bat", "cmd", "dll"];
const CONTAINERS: &[&str] = &[
    "ai",
    "projects",
    "ueprojects",
    "unrealprojects",
    "code",
    "models",
    "work",
    "src",
];
const NOT_A_PROJECT: &[&str] = &[
    "users",
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "epic",
    "$recycle.bin",
    "system volume information",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub key: String,
    pub label: String,
    pub path: String,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectGroup {
    pub key: String,
    pub label: String,
    pub basis: &'static str,
    pub dir: String,
    pub vram_bytes: u64,
    pub cpu_percent: f32,
    pub ram_bytes: u64,
    pub gpu_percent: f32,
    pub power_watts: Option<f32>,
    pub process_count: usize,
    pub pids: Vec<(u32, i64)>,
    pub task: String,
    /// Executable that represents the group, used for the row icon.
    pub icon_path: String,
    /// True when VRAM was distributed from GPU utilization instead of per-process data.
    pub estimated: bool,
}

#[derive(Clone, Debug)]
struct Attributed {
    key: String,
    label: String,
    basis: &'static str,
    dir: String,
}

fn normalize_path(raw: &str) -> Option<String> {
    let mut text = raw.trim().trim_matches('"').trim_matches('\'').to_owned();
    for suffix in [',', ';', ')', ']', '}'] {
        if text.ends_with(suffix) {
            text.pop();
        }
    }
    text = text.replace('/', "\\");
    while text.ends_with('\\') {
        text.pop();
    }
    if text.len() < 4 {
        return None;
    }
    let bytes = text.as_bytes();
    let looks_absolute =
        bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes.get(2) == Some(&b'\\');
    looks_absolute.then_some(text)
}

fn extract_paths(command_line: &str, exe_path: &str) -> Vec<String> {
    let mut raw = Vec::new();
    let bytes = command_line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'"' {
            index += 1;
            continue;
        }
        let start = index + 1;
        let Some(end) = command_line[start..].find('"').map(|end| start + end) else {
            break;
        };
        raw.push(command_line[start..end].to_owned());
        index = end + 1;
    }
    for token in command_line.split_whitespace() {
        let token = token.trim_matches('"');
        let token = token.split_once('=').map_or(token, |(_, value)| value);
        if token.len() >= 4 {
            raw.push(token.to_owned());
        }
    }
    if !exe_path.is_empty() {
        raw.push(exe_path.to_owned());
    }

    let mut script_dirs = Vec::new();
    let mut binary_dirs = Vec::new();
    let mut arg_dirs = Vec::new();
    for entry in raw {
        let Some(normalized) = normalize_path(&entry) else {
            continue;
        };
        let last = normalized.rsplit('\\').next().unwrap_or("");
        let extension = last
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        let has_extension = extension.is_some();
        let dir = if has_extension {
            normalized
                .rsplit_once('\\')
                .map_or_else(String::new, |(parent, _)| parent.to_owned())
        } else {
            normalized
        };
        if dir.len() < 4 {
            continue;
        }
        let bucket = match extension.as_deref() {
            Some(ext) if BINARY_EXTENSIONS.contains(&ext) => &mut binary_dirs,
            Some(ext) if SCRIPT_EXTENSIONS.contains(&ext) => &mut script_dirs,
            _ => &mut arg_dirs,
        };
        if !bucket.contains(&dir) {
            bucket.push(dir);
        }
    }
    script_dirs
        .into_iter()
        .chain(binary_dirs)
        .chain(arg_dirs)
        .collect()
}

fn segments(dir: &str) -> Vec<&str> {
    dir.split('\\').filter(|part| !part.is_empty()).collect()
}

fn lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

fn is_under(target: &str, root: &str) -> bool {
    let target = lower(target);
    let root = lower(root.trim_end_matches('\\'));
    !root.is_empty() && (target == root || target.starts_with(&format!("{root}\\")))
}

fn find_segment<'a>(parts: &'a [&str], name: &str) -> Option<(&'a str, usize)> {
    parts
        .iter()
        .position(|part| part.eq_ignore_ascii_case(name))
        .map(|index| (parts[index], index))
}

fn attribute(process: &ProcessSample, workspaces: &[Workspace]) -> Attributed {
    let dirs = extract_paths(&process.command_line, &process.exe_path);

    for dir in &dirs {
        for workspace in workspaces {
            if is_under(dir, &workspace.path) {
                return Attributed {
                    key: workspace.key.clone(),
                    label: workspace.label.clone(),
                    basis: "workspace",
                    dir: dir.clone(),
                };
            }
        }
    }

    for dir in &dirs {
        let parts = segments(dir);
        if let Some((_, index)) = find_segment(&parts, "Desktop")
            && let Some(name) = parts.get(index + 1)
        {
            return Attributed {
                key: format!("desktop:{}", lower(name)),
                label: (*name).to_owned(),
                basis: "desktop",
                dir: dir.clone(),
            };
        }
    }

    for dir in &dirs {
        let parts = segments(dir);
        if let Some(container) = parts
            .get(1)
            .filter(|name| CONTAINERS.contains(&lower(name).as_str()))
            && let Some(project) = parts.get(2)
        {
            return Attributed {
                key: format!(
                    "dir:{}\\{}\\{}",
                    lower(parts[0]),
                    lower(container),
                    lower(project)
                ),
                label: (*project).to_owned(),
                basis: "path",
                dir: dir.clone(),
            };
        }
    }

    for dir in &dirs {
        let parts = segments(dir);
        if let Some((_, index)) = parts
            .iter()
            .position(|part| {
                part.eq_ignore_ascii_case("Program Files")
                    || part.eq_ignore_ascii_case("Program Files (x86)")
            })
            .map(|index| (parts[index], index))
            && let Some(product) = parts.get(index + 1)
        {
            let label = parts.get(index + 2).copied().unwrap_or(product);
            return Attributed {
                key: format!("app:{}", lower(label)),
                label: label.to_owned(),
                basis: "software",
                dir: dir.clone(),
            };
        }
        if let Some((_, index)) = find_segment(&parts, "Programs")
            && index > 0
            && parts[index - 1].eq_ignore_ascii_case("Local")
            && let Some(product) = parts.get(index + 1)
        {
            return Attributed {
                key: format!("app:{}", lower(product)),
                label: (*product).to_owned(),
                basis: "software",
                dir: dir.clone(),
            };
        }
        if let Some((_, index)) = find_segment(&parts, "Roaming")
            && let Some(product) = parts.get(index + 1)
        {
            return Attributed {
                key: format!("app:{}", lower(product)),
                label: (*product).to_owned(),
                basis: "software",
                dir: dir.clone(),
            };
        }
    }

    for dir in &dirs {
        let parts = segments(dir);
        let Some(first) = parts.first() else {
            continue;
        };
        if !first.ends_with(':') {
            continue;
        }
        if parts
            .get(1)
            .is_some_and(|name| !NOT_A_PROJECT.contains(&lower(name).as_str()))
        {
            let name = parts[1];
            return Attributed {
                key: format!("root:{}", lower(dir)),
                label: name.to_owned(),
                basis: "path",
                dir: dir.clone(),
            };
        }
    }

    for dir in &dirs {
        let parts = segments(dir);
        if parts.first().is_some_and(|part| {
            part.eq_ignore_ascii_case("Windows") || part.eq_ignore_ascii_case("ProgramData")
        }) {
            return Attributed {
                key: "system:windows".to_owned(),
                label: "Windows".to_owned(),
                basis: "system",
                dir: dir.clone(),
            };
        }
    }

    for dir in dirs.iter().rev() {
        if let Some(last) = segments(dir).last() {
            return Attributed {
                key: format!("dir:{}", lower(dir)),
                label: (*last).to_owned(),
                basis: "exe",
                dir: dir.clone(),
            };
        }
    }

    let name = if process.name.is_empty() {
        format!("PID {}", process.pid)
    } else {
        process.name.clone()
    };
    Attributed {
        key: format!("proc:{}", lower(&name)),
        label: name,
        basis: "process",
        dir: String::new(),
    }
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn script_name(command_line: &str) -> Option<String> {
    command_line
        .split_whitespace()
        .map(|token| token.trim_matches('"'))
        .find(|token| {
            let token = token.to_ascii_lowercase();
            SCRIPT_EXTENSIONS
                .iter()
                .any(|ext| token.ends_with(&format!(".{ext}")))
        })
        .map(|token| token.rsplit(['\\', '/']).next().unwrap_or(token).to_owned())
}

/// One short sentence describing what a process is doing, without probing.
pub fn describe_process(process: &ProcessSample) -> String {
    let name = process.name.to_ascii_lowercase();
    if name.contains("llama-server") || name.contains("ollama") || name.contains("lm studio") {
        return "本地模型服务".to_owned();
    }
    if name.contains("comfy")
        || process
            .command_line
            .to_ascii_lowercase()
            .contains("comfyui")
    {
        return "ComfyUI".to_owned();
    }
    if name.contains("flowedge") {
        return "FlowEdge".to_owned();
    }
    if name.starts_with("python")
        && let Some(script) = script_name(&process.command_line)
    {
        return truncate(&format!("Python · {script}"), 44);
    }
    if name.starts_with("node")
        && let Some(script) = script_name(&process.command_line)
    {
        return truncate(&format!("Node · {script}"), 44);
    }
    if name.contains("unreal")
        && let Some(project) = process
            .command_line
            .split_whitespace()
            .find(|token| token.to_ascii_lowercase().ends_with(".uproject"))
    {
        let project = project.rsplit(['\\', '/']).next().unwrap_or(project);
        return truncate(&format!("UE · {project}"), 44);
    }
    if !process.file_description.is_empty() {
        return truncate(&process.file_description, 44);
    }
    truncate(&process.name, 44)
}

/// When no per-process VRAM is reported, attribute adapter usage by GPU share so
/// the project table still shows meaningful magnitudes instead of dashes.
pub fn estimate_vram_by_gpu_share(projects: &mut [ProjectGroup], used_vram: u64) {
    if used_vram == 0 {
        return;
    }
    let reported: u64 = projects.iter().map(|project| project.vram_bytes).sum();
    let remaining = used_vram.saturating_sub(reported);
    let missing_gpu: f32 = projects
        .iter()
        .filter(|project| project.vram_bytes == 0 && project.gpu_percent > 0.0)
        .map(|project| project.gpu_percent)
        .sum();
    if remaining == 0 || missing_gpu <= 0.0 {
        return;
    }
    for project in projects
        .iter_mut()
        .filter(|project| project.vram_bytes == 0 && project.gpu_percent > 0.0)
    {
        let share = project.gpu_percent / missing_gpu;
        project.vram_bytes = (remaining as f64 * f64::from(share)) as u64;
        project.estimated = true;
    }
}

pub fn aggregate(processes: &[ProcessSample], workspaces: &[Workspace]) -> Vec<ProjectGroup> {
    let mut groups: BTreeMap<String, ProjectGroup> = BTreeMap::new();
    for process in processes {
        let vram = process.gpu_dedicated_bytes;
        let gpu = process.gpu_percent;
        let cpu = process.cpu_percent.clamp(0.0, 100.0);
        let ram = process.working_set_size;
        if vram == 0 && gpu <= 0.0 && cpu <= 0.0 && ram == 0 {
            continue;
        }
        let attributed = attribute(process, workspaces);
        let group = groups
            .entry(attributed.key.clone())
            .or_insert_with(|| ProjectGroup {
                key: attributed.key,
                label: truncate(&attributed.label, 44),
                basis: attributed.basis,
                dir: attributed.dir,
                task: describe_process(process),
                icon_path: process.exe_path.to_string(),
                ..ProjectGroup::default()
            });
        if group.icon_path.is_empty() && !process.exe_path.is_empty() {
            group.icon_path = process.exe_path.to_string();
        }
        group.vram_bytes = group.vram_bytes.saturating_add(vram);
        group.cpu_percent += cpu;
        group.ram_bytes = group.ram_bytes.saturating_add(ram);
        group.gpu_percent += gpu;
        group.process_count += 1;
        group.pids.push((process.pid, process.create_time));
        if group.task.is_empty() {
            group.task = describe_process(process);
        }
    }
    let mut out: Vec<ProjectGroup> = groups.into_values().collect();
    out.sort_by(|a, b| {
        b.vram_bytes
            .cmp(&a.vram_bytes)
            .then_with(|| b.cpu_percent.total_cmp(&a.cpu_percent))
            .then_with(|| a.label.cmp(&b.label))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample;

    #[test]
    fn script_path_names_the_work_not_the_interpreter() {
        let processes = vec![sample(
            10,
            "python.exe",
            r"D:\Programs\Python311\python.exe",
            r#""D:\Programs\Python311\python.exe" "D:\AI\ComfyUI-H3\main.py" --port 8189"#,
            6 * 1024 * 1024 * 1024,
            12.0,
            1024 * 1024,
        )];
        let groups = aggregate(&processes, &[]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].label, "ComfyUI-H3");
        assert_eq!(groups[0].basis, "path");
    }

    #[test]
    fn desktop_and_program_files_rules_match_the_host_panel() {
        let processes = vec![
            sample(
                11,
                "ArenaDemo.exe",
                r"C:\Program Files\Epic Games\ArenaDemo\ArenaDemo.exe",
                r#""C:\Program Files\Epic Games\ArenaDemo\ArenaDemo.exe""#,
                1024,
                1.0,
                1024,
            ),
            sample(
                12,
                "designer.exe",
                r"C:\Users\me\Desktop\atelier\designer.exe",
                r#""C:\Users\me\Desktop\atelier\designer.exe""#,
                1024,
                1.0,
                1024,
            ),
        ];
        let groups = aggregate(&processes, &[]);
        assert!(groups.iter().any(|group| group.key == "app:arenademo"));
        assert!(groups.iter().any(|group| group.key == "desktop:atelier"));
    }

    #[test]
    fn gpu_share_estimation_fills_missing_project_vram() {
        let mut groups = vec![
            ProjectGroup {
                key: "a".to_owned(),
                gpu_percent: 75.0,
                ..ProjectGroup::default()
            },
            ProjectGroup {
                key: "b".to_owned(),
                gpu_percent: 25.0,
                ..ProjectGroup::default()
            },
        ];
        estimate_vram_by_gpu_share(&mut groups, 8 << 30);
        assert_eq!(groups[0].vram_bytes, 6 << 30);
        assert_eq!(groups[1].vram_bytes, 2 << 30);
        assert!(groups.iter().all(|group| group.estimated));

        groups[0].vram_bytes = 1 << 30;
        groups[0].estimated = false;
        groups[1].vram_bytes = 0;
        groups[1].estimated = false;
        estimate_vram_by_gpu_share(&mut groups, 8 << 30);
        assert_eq!(groups[0].vram_bytes, 1 << 30);
        assert!(!groups[0].estimated);
        assert_eq!(groups[1].vram_bytes, 7 << 30);
        assert!(groups[1].estimated);
    }

    #[test]
    fn workspace_rule_wins_over_desktop() {
        let processes = vec![sample(
            13,
            "node.exe",
            r"C:\Program Files\nodejs\node.exe",
            r#""C:\Program Files\nodejs\node.exe" "C:\Users\me\Desktop\lab\server.mjs""#,
            1024,
            1.0,
            1024,
        )];
        let workspaces = vec![Workspace {
            key: "ws:lab".to_owned(),
            label: "Lab".to_owned(),
            path: r"C:\Users\me\Desktop\lab".to_owned(),
        }];
        let groups = aggregate(&processes, &workspaces);
        assert_eq!(groups[0].label, "Lab");
        assert_eq!(groups[0].basis, "workspace");
    }
}
