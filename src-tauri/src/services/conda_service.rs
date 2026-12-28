use crate::domain::models::{CondaEnvironment, OperationResult};
use crate::services::process_service::{failure, resolve_program, run, run_with_env};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use crate::services::scan_service::{ScanCache, SCAN_TTL, bounded_map};

static INVENTORY: ScanCache<Vec<CondaEnvironment>> = ScanCache::new(SCAN_TTL);
pub fn invalidate_cache() { INVENTORY.invalidate(); }

const ANACONDA_DEFAULT_CHANNELS: [&str; 3] = [
    "https://repo.anaconda.com/pkgs/main",
    "https://repo.anaconda.com/pkgs/r",
    "https://repo.anaconda.com/pkgs/msys2",
];

#[derive(Debug, Deserialize)]
struct CondaEnvironmentList {
    envs: Vec<String>,
    #[serde(default)]
    envs_details: HashMap<String, CondaEnvironmentMeta>,
}

#[derive(Debug, Deserialize)]
struct CondaEnvironmentMeta {
    name: Option<String>,
    active: Option<bool>,
    base: Option<bool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PythonVersionCache(HashMap<String, PythonVersionCacheEntry>);

#[derive(Debug, Serialize, Deserialize)]
struct PythonVersionCacheEntry {
    versions: Vec<String>,
    updated_at: u64,
}

async fn conda_program() -> Result<String, String> {
    resolve_program(if cfg!(windows) { "conda" } else { "conda" }).await.ok_or_else(|| "未检测到 Conda，请先安装 Miniconda 或 Anaconda".into())
}

async fn run_conda(args: &[String]) -> Result<crate::services::process_service::ProcessOutput, String> {
    let program = conda_program().await?;
    let cache = writable_conda_package_cache_dir().await?;
    let cache = cache.to_string_lossy().to_string();
    Ok(run_with_env(&program, args, None, &[("CONDA_PKGS_DIRS", cache.as_str())]).await)
}

fn conda_package_cache_candidates() -> Vec<PathBuf> {
    if cfg!(windows) {
        let mut candidates = Vec::new();
        if let Some(value) = std::env::var_os("LOCALAPPDATA") { candidates.push(PathBuf::from(value).join("conda").join("pkgs")); }
        candidates.push(std::env::temp_dir().join("WJ Python Manager").join("conda-pkgs"));
        candidates
    } else {
        vec![home_dir().join(".conda").join("pkgs"), std::env::temp_dir().join("wj-python-manager").join("conda-pkgs")]
    }
}

async fn writable_conda_package_cache_dir() -> Result<PathBuf, String> {
    let mut errors = Vec::new();
    for candidate in conda_package_cache_candidates() {
        match tokio::fs::create_dir_all(&candidate).await {
            Ok(()) => return Ok(candidate),
            Err(error) => errors.push(format!("{}: {error}", candidate.display())),
        }
    }
    Err(format!("没有可写的 Conda 包缓存目录：{}", errors.join("；")))
}

fn python_executable(prefix: &Path) -> PathBuf {
    if cfg!(windows) { prefix.join("python.exe") } else { prefix.join("bin").join("python") }
}

fn export_directory() -> PathBuf {
    home_dir().join("Documents").join("WJ Python Manager").join("exports")
}

fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn safe_file_name(name: &str) -> String {
    let value = name.trim().chars().map(|character| if "<>:/|?*\"".contains(character) { '_' } else { character }).collect::<String>();
    if value.is_empty() { "conda-environment".into() } else { value }
}

fn spec_name(spec: &str) -> String {
    spec.trim().trim_start_matches("- ").split(|c: char| matches!(c, '=' | '<' | '>' | '!' | '~' | '[' | ':' | ' ')).next().unwrap_or("").to_ascii_lowercase()
}

fn is_conda_only(name: &str) -> bool {
    matches!(name, "conda-anaconda-telemetry" | "conda-anaconda-tos" | "anaconda_prompt" | "anaconda_powershell_prompt")
}

pub fn default_export_file(name: &str) -> String {
    export_directory().join(format!("{}.yml", safe_file_name(name))).to_string_lossy().to_string()
}

pub fn default_export_directory() -> String {
    export_directory().to_string_lossy().to_string()
}

async fn python_version(prefix: &Path) -> String {
    let executable = python_executable(prefix);
    let Some(program) = executable.to_str() else { return "未知".into() };
    let result = run(program, &["--version".into()], None).await;
    result.stdout.lines().chain(result.stderr.lines()).next().unwrap_or("未知").trim().replace("Python ", "")
}

async fn package_count(prefix: &Path) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(prefix.join("conda-meta")).await else { return 0 };
    let mut count = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry.file_name().to_string_lossy().ends_with(".json") { count += 1; }
    }
    count
}

fn parse_environment_list(stdout: &str, stderr: &str) -> Result<CondaEnvironmentList, String> {
    let mut last_error = None;
    for output in [stdout, stderr] {
        let output = output.trim_start_matches('\u{feff}');
        for (start, _) in output.match_indices('{') {
            let mut deserializer = serde_json::Deserializer::from_str(&output[start..]);
            match CondaEnvironmentList::deserialize(&mut deserializer) {
                Ok(parsed) => return Ok(parsed),
                Err(error) => last_error = Some(error.to_string()),
            }
        }
    }

    let detail = [stderr, stdout]
        .into_iter()
        .map(str::trim)
        .find(|value| !value.is_empty());
    Err(match (last_error, detail) {
        (Some(error), _) => format!("解析 Conda 环境失败: {error}"),
        (None, Some(detail)) => format!("Conda 未返回有效环境 JSON: {detail}"),
        (None, None) => "Conda 未返回环境 JSON".into(),
    })
}

pub async fn list_prefixes() -> Result<Vec<PathBuf>, String> {
    Ok(list().await?.into_iter().map(|environment| PathBuf::from(environment.prefix)).collect())
}

pub async fn list() -> Result<Vec<CondaEnvironment>, String> {
    let program = conda_program().await?;
    INVENTORY.get(&program, list_uncached).await
}

async fn list_uncached() -> Result<Vec<CondaEnvironment>, String> {
    let result = run_conda(&["env".into(), "list".into(), "--json".into()]).await?;
    if !result.ok { return Err(failure(&result, "读取 Conda 环境失败")); }
    let parsed = parse_environment_list(&result.stdout, &result.stderr)?;
    let active = std::env::var("CONDA_PREFIX").unwrap_or_default();
    let CondaEnvironmentList { envs, envs_details } = parsed;
    let mut probes = Vec::with_capacity(envs.len());
    let mut seen = HashSet::new();
    for prefix in envs {
        let normalized = prefix.to_ascii_lowercase();
        if !seen.insert(normalized) { continue; }
        let path = PathBuf::from(&prefix);
        let metadata = envs_details.get(&prefix);
        let name = metadata.and_then(|item| item.name.clone()).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| {
            if metadata.and_then(|item| item.base).unwrap_or(false) {
                "base".into()
            } else {
                path.file_name().map(|item| item.to_string_lossy().to_string()).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| "未命名环境".into())
            }
        });
        let is_active = metadata.and_then(|item| item.active).unwrap_or(prefix.eq_ignore_ascii_case(&active));
        probes.push((name, prefix, is_active));
    }
    let mut environments = bounded_map(probes, |(name, prefix, active)| async move {
        let path = PathBuf::from(&prefix);
        let (python, package_count) = tokio::join!(python_version(&path), package_count(&path));
        CondaEnvironment { name, prefix, python, package_count, active }
    }).await;
    environments.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(environments)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn base_access_probe_preserves_history_and_handles_read_only_files() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("wj-base-probe-{}", std::process::id()));
        let meta = root.join("conda-meta");
        let history = meta.join("history");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&meta).unwrap();
        assert_eq!(super::base_writable(&root), None);
        assert!(!history.exists());
        fs::write(&history, "original history").unwrap();
        assert_eq!(super::base_writable(&root), Some(true));
        let original = fs::metadata(&history).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&history, readonly).unwrap();
        let access = super::base_writable(&root);
        fs::set_permissions(&history, original).unwrap();
        assert_eq!(access, Some(false));
        assert_eq!(fs::read_to_string(&history).unwrap(), "original history");
        fs::remove_file(history).unwrap();
        fs::remove_dir(meta).unwrap();
        fs::remove_dir(root).unwrap();
    }

    use super::{is_conda_tos_error, parse_environment_list, parse_json_value, rewrite_clone_yaml};
    use crate::services::process_service::ProcessOutput;

    #[test]
    fn parses_json_from_stderr_when_stdout_is_empty() {
        let parsed = parse_environment_list(
            "",
            r#"{"envs":["D:\\conda"],"envs_details":{}}"#,
        ).expect("Conda JSON should be parsed from stderr");

        assert_eq!(parsed.envs, vec!["D:\\conda"]);
    }

    #[test]
    fn ignores_diagnostics_before_json() {
        let parsed = parse_environment_list(
            "plugin: warning {ignored}\n{\"envs\":[],\"envs_details\":{}}\n",
            "",
        ).expect("Conda JSON should be parsed after diagnostics");

        assert!(parsed.envs.is_empty());
    }

    #[test]
    fn reports_empty_output_without_eof_error() {
        let error = parse_environment_list("", "").expect_err("empty output should fail");

        assert_eq!(error, "Conda 未返回环境 JSON");
    }

    #[test]
    fn clone_rewrite_keeps_nested_pip_packages_and_removes_unsafe_specs() {
        let yaml = "name: base\nchannels:\n  - defaults\ndependencies:\n  - python=3.13\n  - conda-anaconda-tos=1\n  - pip:\n    - requests==2.32.0\nprefix: C:\\old";
        let rewritten = rewrite_clone_yaml(yaml, "new-env", Some("3.14"), true, true, Some("conda-forge"));
        assert!(rewritten.contains("name: new-env"));
        assert!(rewritten.contains("  - python=3.14"));
        assert!(rewritten.contains("requests==2.32.0"));
        assert!(!rewritten.contains("conda-anaconda-tos"));
        assert!(!rewritten.contains("prefix:"));
        assert!(rewritten.contains("  - conda-forge"));
    }

    #[test]
    fn version_search_accepts_diagnostic_prefix() {
        let value = parse_json_value("warning: plugin\n{\"python\":[]}", "").unwrap();
        assert!(value.get("python").is_some());
    }

    #[test]
    fn detects_noninteractive_conda_tos_failure() {
        let output = ProcessOutput { ok: false, stdout: String::new(), stderr: "CondaToSNonInteractiveError: Terms of Service have not been accepted".into(), command: "conda install".into() };
        assert!(is_conda_tos_error(&output));
    }

    #[test]
    fn stable_search_excludes_numeric_releases_that_require_python_rc() {
        let parsed = serde_json::json!({"python": [
            {"version": "3.15.0rc1", "depends": ["_python_rc"]},
            {"version": "3.15.0", "depends": ["_python_rc >=1"]},
            {"version": "3.14.2", "depends": ["openssl >=3"]},
            {"version": "3.14.10", "depends": []},
            {"version": "3.14.2", "depends": []}
        ]});
        assert_eq!(super::stable_python_versions(&parsed), vec!["3.14.10", "3.14.2"]);
    }

    #[test]
    fn upgrade_conflict_explains_both_rc_and_base_abi_constraints() {
        let output = ProcessOutput { ok: false, stdout: String::new(), stderr: "LibMambaUnsatisfiableError: nothing provides _python_rc; conda-anaconda-tos requires python_abi =3.14 *_cp314".into(), command: "conda install".into() };
        let message = super::python_upgrade_failure(&output);
        assert!(message.contains("候选版"));
        assert!(message.contains("defaults"));
        assert!(message.contains("新建"));
        assert!(message.contains(&output.stderr));
    }

    #[test]
    fn upgrade_pins_patch_version_without_matching_rc_builds() {
        assert_eq!(super::python_upgrade_spec("3.15.0"), "python==3.15.0");
        assert_eq!(super::python_upgrade_spec("3.14"), "python=3.14");
    }

    #[tokio::test]
    #[ignore = "requires network and local Conda installation; read-only integration check"]
    async fn local_python_version_search_returns_or_reports_error() {
        let result = super::search_python("3.13".into(), "conda-forge".into()).await;
        assert!(result.is_ok() || result.unwrap_err().contains("Conda"));
    }
}

pub async fn create(name: String, mode: String, source: Option<String>, target_python_version: Option<String>, clone_python: bool, clone_packages: bool, python_version_value: Option<String>, channel: Option<String>, packages: Vec<String>) -> Result<OperationResult, String> {
    crate::services::task_service::set_stage("检查参数并准备 Conda 环境");
    if name.trim().is_empty() { return Err("环境名称不能为空".into()); }
    if name == "." || name == ".." || name.contains(['/', '\\', ':']) { return Err("环境名称不能包含路径分隔符".into()); }
    let mut args = vec!["create".into(), "-n".into(), name.clone()];
    if mode == "clone" {
        let source_name = source.filter(|value| !value.trim().is_empty()).ok_or_else(|| "请选择要克隆的源环境".to_string())?;
        let target_version = target_python_version.filter(|value| !value.trim().is_empty());
        if clone_python && clone_packages && target_version.is_none() {
            args.extend(["--clone".into(), source_name]);
        } else {
            crate::services::task_service::set_stage("读取源环境的依赖配置");
            let exported = run_conda(&["env".into(), "export".into(), "-n".into(), source_name, "--no-builds".into()]).await?;
            if !exported.ok { return Err(failure(&exported, "读取源 Conda 环境失败")); }
            let yaml = rewrite_clone_yaml(&exported.stdout, &name, target_version.as_deref(), clone_python, clone_packages, channel.as_deref());
            let temporary = std::env::temp_dir().join(format!("wj-python-clone-{}-{}.yml", std::process::id(), name));
            tokio::fs::write(&temporary, yaml).await.map_err(|error| format!("写入克隆配置失败: {error}"))?;
            crate::services::task_service::set_stage("求解依赖并克隆 Conda 环境");
            let result = run_conda(&["env".into(), "create".into(), "-f".into(), temporary.to_string_lossy().to_string(), "-y".into()]).await;
            let _ = tokio::fs::remove_file(&temporary).await;
            let result = result?;
            if !result.ok { return Err(failure(&result, "克隆 Conda 环境失败")); }
            return Ok(OperationResult { ok: true, message: format!("Conda 环境 {name} 创建完成"), command: result.command, output: [result.stdout, result.stderr].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join("\n") });
        }
    } else {
        if let Some(channel) = channel.filter(|value| !value.is_empty() && value != "defaults") { args.extend(["-c".into(), channel, "--override-channels".into()]); }
        if let Some(version) = python_version_value.filter(|value| !value.is_empty()) { args.push(format!("python={version}")); }
        args.extend(packages.into_iter().filter(|value| !value.trim().is_empty()));
    }
    args.push("-y".into());
    crate::services::task_service::set_stage("求解依赖并创建 Conda 环境");
    let result = run_conda(&args).await?;
    if !result.ok { return Err(failure(&result, "创建 Conda 环境失败")); }
    Ok(OperationResult { ok: true, message: format!("Conda 环境 {name} 创建完成"), command: result.command, output: [result.stdout, result.stderr].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join("\n") })
}

fn rewrite_clone_yaml(content: &str, name: &str, target_python: Option<&str>, clone_python: bool, clone_packages: bool, channel: Option<&str>) -> String {
    let mut result = Vec::new();
    let mut in_dependencies = false;
    let mut in_pip = false;
    let mut has_python = false;
    for line in content.lines() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if trimmed.starts_with("name:") {
            result.push(format!("name: {name}"));
            continue;
        }
        if trimmed.starts_with("prefix:") { continue; }
        if trimmed == "channels:" {
            result.push("channels:".into());
            if let Some(channel) = channel.filter(|value| !value.is_empty() && *value != "defaults") {
                result.push(format!("  - {channel}"));
            } else {
                result.push("  - defaults".into());
            }
            in_dependencies = false;
            continue;
        }
        if trimmed == "dependencies:" {
            in_dependencies = true;
            in_pip = false;
            result.push("dependencies:".into());
            continue;
        }
        if in_dependencies && indent == 2 && trimmed.starts_with("- ") {
            let spec = trimmed.trim_start_matches("- ").trim();
            let package = spec_name(spec);
            in_pip = package == "pip" && spec.ends_with(':');
            if package == "python" {
                has_python = true;
                if clone_python {
                    let current = spec.split('=').nth(1).unwrap_or("");
                    let selected = target_python.unwrap_or(current);
                    result.push(if selected.is_empty() { "  - python".into() } else { format!("  - python={selected}") });
                }
            } else if clone_packages && !is_conda_only(&package) {
                result.push(line.to_string());
            }
            continue;
        }
        if in_dependencies && in_pip {
            if clone_packages && (indent > 2 || trimmed.is_empty()) { result.push(line.to_string()); }
            continue;
        }
        if in_dependencies && indent < 2 && !trimmed.is_empty() {
            in_dependencies = false;
        }
        if !in_dependencies { result.push(line.to_string()); }
    }
    if clone_python && !has_python {
        if let Some(index) = result.iter().position(|line| line.trim() == "dependencies:") { result.insert(index + 1, "  - python".into()); }
        else { result.push("dependencies:".into()); result.push("  - python".into()); }
    }
    result.join("\n")
}

pub async fn remove(name: String) -> Result<OperationResult, String> {
    if name == "base" || name.trim().is_empty() { return Err("不能删除 base 环境或空环境名".into()); }
    let args = vec!["env".into(), "remove".into(), "-n".into(), name.clone(), "-y".into()];
    let result = run_conda(&args).await?;
    if !result.ok { return Err(failure(&result, "删除 Conda 环境失败")); }
    Ok(OperationResult { ok: true, message: format!("Conda 环境 {name} 已删除"), command: result.command, output: result.stdout })
}

pub async fn export(name: String, path: String) -> Result<OperationResult, String> {
    // Conda 26+ no longer infers the export format from arbitrary filenames.
    // The application uses YAML for all environment exports, including
    // automatically generated pre-upgrade backups.
    let args = vec![
        "export".into(),
        "-n".into(),
        name,
        "--format".into(),
        "environment-yaml".into(),
        "-f".into(),
        path,
    ];
    let result = run_conda(&args).await?;
    if !result.ok { return Err(failure(&result, "导出 Conda 环境失败")); }
    Ok(OperationResult { ok: true, message: "Conda 环境导出完成".into(), command: result.command, output: result.stdout })
}

pub async fn export_all(directory: String) -> Result<OperationResult, String> {
    if directory.trim().is_empty() { return Err("缺少导出目录".into()); }
    tokio::fs::create_dir_all(&directory).await.map_err(|error| format!("创建导出目录失败: {error}"))?;
    let environments = list().await?;
    let mut logs = Vec::new();
    for environment in environments {
        let file = PathBuf::from(&directory).join(format!("{}.yml", environment.name));
        logs.push(export(environment.name, file.to_string_lossy().to_string()).await?.output);
    }
    Ok(OperationResult { ok: true, message: "全部 Conda 环境导出完成".into(), command: "conda env export (all)".into(), output: logs.join("\n\n") })
}

pub async fn import(path: String, name: Option<String>) -> Result<OperationResult, String> {
    crate::services::task_service::set_stage("读取 YAML 并安装环境依赖");
    if !Path::new(&path).is_file() { return Err("YAML 文件不存在".into()); }
    let mut args = vec!["env".into(), "create".into(), "-f".into(), path, "-y".into()];
    if let Some(name) = name.filter(|value| !value.trim().is_empty()) { args.extend(["-n".into(), name]); }
    let result = run_conda(&args).await?;
    if !result.ok { return Err(failure(&result, "导入 Conda 环境失败")); }
    Ok(OperationResult { ok: true, message: "Conda 环境导入完成".into(), command: result.command, output: result.stdout })
}

fn cache_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|value| PathBuf::from(value).join(".config")))
    }?;
    Some(base.join("WJ Python Manager").join("conda-python-versions.json"))
}

async fn search_python_uncached(version: String, channel: String) -> Result<Vec<String>, String> {
    let mut args = vec!["search".into()];
    if channel != "defaults" && !channel.is_empty() { args.extend(["-c".into(), channel, "--override-channels".into()]); }
    args.extend([format!("python{}", if version.is_empty() { String::new() } else { format!("={version}") }), "--json".into()]);
    let result = run_conda(&args).await?;
    if !result.ok { return Err(failure(&result, "查询 Python 版本失败")); }
    let parsed = parse_json_value(&result.stdout, &result.stderr)?;
    Ok(stable_python_versions(&parsed))
}

fn stable_python_versions(parsed: &serde_json::Value) -> Vec<String> {
    let mut versions: Vec<String> = parsed.get("python").and_then(|value| value.as_array()).into_iter().flatten()
        .filter(|record| !record.get("depends").and_then(|value| value.as_array()).into_iter().flatten()
            .filter_map(|value| value.as_str()).any(|dependency| spec_name(dependency) == "_python_rc"))
        .filter_map(|record| record.get("version").and_then(|value| value.as_str()))
        .filter(|version| version.split('.').count() == 3 && version.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())))
        .map(str::to_owned).collect();
    versions.sort_by(|left, right| right.split('.').map(|part| part.parse::<u32>().unwrap_or(0)).cmp(left.split('.').map(|part| part.parse::<u32>().unwrap_or(0))));
    versions.dedup();
    versions
}

fn parse_json_value(stdout: &str, stderr: &str) -> Result<serde_json::Value, String> {
    for output in [stdout, stderr] {
        let text = output.trim_start_matches('\u{feff}');
        if let Ok(value) = serde_json::from_str(text) { return Ok(value); }
        for (start, _) in text.match_indices('{') {
            if let Ok(value) = serde_json::from_str(&text[start..]) { return Ok(value); }
        }
    }
    Err("Conda 未返回有效版本 JSON".into())
}

pub async fn search_python(version: String, channel: String) -> Result<Vec<String>, String> {
    search_python_cached(version, channel, false).await
}

pub async fn refresh_python(version: String, channel: String) -> Result<Vec<String>, String> {
    search_python_cached(version, channel, true).await
}

async fn cleanup_stale_conda_transaction_files() -> Result<(), String> {
    if !cfg!(windows) { return Ok(()); }
    let program = conda_program().await?;
    let path = Path::new(&program);
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else { return Ok(()); };
    if !file_name.eq_ignore_ascii_case("conda.exe") { return Ok(()); }
    let Some(directory) = path.parent() else { return Ok(()); };
    let prefix = format!("{file_name}.c~");
    let trash_prefix = format!("{prefix}.conda_trash").to_ascii_lowercase();
    let mut entries = tokio::fs::read_dir(directory).await.map_err(|error| format!("读取 Conda 临时文件失败：{error}"))?;
    while let Some(entry) = entries.next_entry().await.map_err(|error| format!("读取 Conda 临时文件失败：{error}"))? {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.eq_ignore_ascii_case(&prefix) || name.to_ascii_lowercase().starts_with(&trash_prefix) {
            tokio::fs::remove_file(entry.path()).await.map_err(|error| format!("无法清理 Conda 上次升级残留文件 {}：{error}。请关闭其他 Conda/终端进程后重试。", entry.path().display()))?;
        }
    }
    Ok(())
}

fn python_upgrade_failure(result: &crate::services::process_service::ProcessOutput) -> String {
    let detail = failure(result, "Conda Python 升级失败");
    if detail.contains("splitext") && detail.contains("conda.exe.c~") {
        "当前 Conda 版本在 Windows 清理升级临时文件时发生已知错误，请先升级 Conda 至 26.7 或更高版本后重试。".into()
    } else if detail.contains("WinError 5") {
        "升级 base Python 时没有权限替换 Conda 文件，请关闭其他 Conda/终端进程后以管理员权限重试。".into()
    } else {
        let mut hints = Vec::new();
        if detail.contains("_python_rc") {
            hints.push("依赖求解尝试了需要 _python_rc 的候选版构建。请强制刷新并选择正式版本，不要为升级 base 添加候选版测试源。");
        }
        if detail.contains("Unsatisfiable") || detail.contains("unsatisfiable") {
            if detail.contains("conda-anaconda-tos") || detail.contains("conda-anaconda-telemetry") {
                hints.push("当前环境的 Anaconda 组件与目标 Python 存在依赖冲突。对于来自 defaults 的 base，请使用 defaults 并选择兼容版本；需要新版 Python 时，建议在 conda-forge 新建独立环境。");
            } else {
                hints.push("目标 Python 与当前环境的包或版本约束不兼容，请选择兼容版本，或新建独立环境。");
            }
        }
        hints.push(&detail);
        hints.join("\n\n")
    }
}

async fn search_python_cached(version: String, channel: String, force_refresh: bool) -> Result<Vec<String>, String> {
    // Old cache entries did not check the _python_rc dependency.
    let key = format!("stable-v2::{}::{}", channel.trim(), version.trim());
    if !force_refresh {
        if let Some(path) = cache_path() {
            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                if let Ok(cache) = serde_json::from_str::<PythonVersionCache>(&content) {
                    if let Some(entry) = cache.0.get(&key) {
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|value| value.as_secs()).unwrap_or_default();
                        if now.saturating_sub(entry.updated_at) < 3600 {
                            return Ok(entry.versions.clone());
                        }
                    }
                }
            }
        }
    }
    let versions = search_python_uncached(version, channel).await?;
    if let Some(path) = cache_path() {
        if let Some(parent) = path.parent() { let _ = tokio::fs::create_dir_all(parent).await; }
        let mut cache = tokio::fs::read_to_string(&path).await.ok().and_then(|content| serde_json::from_str::<PythonVersionCache>(&content).ok()).unwrap_or_default();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|value| value.as_secs()).unwrap_or_default();
        cache.0.insert(key, PythonVersionCacheEntry { versions: versions.clone(), updated_at: now });
        if let Ok(content) = serde_json::to_string_pretty(&cache) { let _ = tokio::fs::write(path, content).await; }
    }
    Ok(versions)
}

fn python_upgrade_spec(version: &str) -> String {
    if version.split('.').count() == 3 { format!("python=={version}") } else { format!("python={version}") }
}

pub async fn upgrade_python(name: String, version: String, channel: String) -> Result<OperationResult, String> {
    if name.trim().is_empty() || version.trim().is_empty() { return Err("环境名称和目标 Python 版本不能为空".into()); }
    let existing = list().await?.into_iter().find(|e| e.name == name).ok_or("未找到目标环境")?;
    let mut args = vec!["install".into(), "-n".into(), name.clone(), python_upgrade_spec(&version)];
    if channel != "defaults" && !channel.is_empty() { args.extend(["-c".into(), channel, "--override-channels".into()]); }
    args.push("-y".into());
    let mut dry_run = args.clone();
    dry_run.push("--dry-run".into());
    let check = run_conda(&dry_run).await?;
    if !check.ok { return Err(python_upgrade_failure(&check)); }
    tokio::fs::create_dir_all(export_directory()).await.map_err(|e| e.to_string())?;
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis();
    let backup = export_directory().join(format!("{}-before-upgrade-{timestamp}.yml", safe_file_name(&name)));
    export(name, backup.to_string_lossy().to_string()).await?;
    cleanup_stale_conda_transaction_files().await?;
    let result = run_conda(&args).await?;
    if !result.ok { return Err(python_upgrade_failure(&result)); }
    let actual = python_version(Path::new(&existing.prefix)).await;
    let matches = actual == version || (version.split('.').count() < 3 && actual.starts_with(&format!("{version}.")));
    if !matches { return Err(format!("升级后校验失败：期望 {version}，实际 {actual}；备份位于 {}", backup.display())); }
    Ok(OperationResult { ok: true, message: "Conda 环境 Python 升级完成".into(), command: result.command, output: result.stdout })
}

pub fn base_writable(root: &Path) -> Option<bool> {
    // Check access without creating, truncating or writing Conda's transaction history.
    match std::fs::OpenOptions::new().write(true).open(root.join("conda-meta/history")) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

fn base_permission_error(root: &Path) -> String {
    let action = if cfg!(windows) {
        "请在「初始化配置」中以管理员身份打开应用，核对安装目录后重试。若仍无法写入，请联系管理员检查目录权限。"
    } else {
        "请使用对该安装目录有写入权限的账号重试。"
    };
    format!("当前进程无权写入 Conda base 环境（{}）。{action}", root.display())
}

pub async fn upgrade_conda() -> Result<OperationResult, String> {
    let program = conda_program().await?;
    let root = Path::new(&program).parent().and_then(Path::parent);
    if let Some(prefix) = root.filter(|path| base_writable(path) == Some(false)) {
        return Err(base_permission_error(prefix));
    }
    let upgrade_error = |output: &crate::services::process_service::ProcessOutput, message: &str| {
        if output.stdout.contains("EnvironmentNotWritableError") || output.stderr.contains("EnvironmentNotWritableError") {
            return base_permission_error(root.unwrap_or(Path::new("base")));
        }
        failure(output, message)
    };
    let before = run_conda(&["--version".into()]).await?;
    if !before.ok { return Err(failure(&before, "读取 Conda 版本失败")); }
    let args = vec!["install".into(), "-n".into(), "base".into(), "-c".into(), "defaults".into(), "conda".into(), "-y".into()];
    let mut dry_run = args.clone(); dry_run.push("--dry-run".into());
    let check = run_conda(&dry_run).await?;
    if !check.ok {
        if is_conda_tos_error(&check) {
            crate::services::task_service::set_output("需要先接受 Anaconda 官方软件源的服务条款。请在应用中确认后继续。");
            return Err("需要先接受 Anaconda 官方软件源的服务条款。确认后可继续升级。".into());
        }
        return Err(upgrade_error(&check, "Conda 升级依赖检查失败"));
    }

    tokio::fs::create_dir_all(export_directory()).await.map_err(|e| e.to_string())?;
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis();
    let backup = export_directory().join(format!("base-before-conda-upgrade-{timestamp}.yml"));
    export("base".into(), backup.to_string_lossy().to_string()).await?;
    cleanup_stale_conda_transaction_files().await?;
    let result = run_conda(&args).await?;
    if !result.ok { return Err(format!("{}\n备份：{}", upgrade_error(&result, "升级 Conda 失败"), backup.display())); }
    let after = run_conda(&["--version".into()]).await?;
    let output = [result.stdout, result.stderr, format!("升级前：{}", before.stdout), format!("升级后：{}", after.stdout), format!("备份：{}", backup.display())].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join("\n");
    Ok(OperationResult { ok: true, message: "Conda 核心包升级完成".into(), command: result.command, output })
}

pub async fn accept_conda_tos() -> Result<OperationResult, String> {
    let mut outputs = Vec::new();
    for channel in ANACONDA_DEFAULT_CHANNELS {
        let args = vec!["tos".into(), "accept".into(), "--override-channels".into(), "--channel".into(), channel.into()];
        let result = run_conda(&args).await?;
        if !result.ok { return Err(failure(&result, "接受 Anaconda 软件源条款失败")); }
        outputs.extend([result.stdout, result.stderr].into_iter().filter(|value| !value.trim().is_empty()));
    }
    Ok(OperationResult {
        ok: true,
        message: "Anaconda 官方软件源条款已接受，可以继续升级 Conda".into(),
        command: "conda tos accept --override-channels".into(),
        output: outputs.join("\n"),
    })
}

fn is_conda_tos_error(output: &crate::services::process_service::ProcessOutput) -> bool {
    let text = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
    text.contains("condatosnoninteractiveerror") || text.contains("terms of service have not been accepted")
}
