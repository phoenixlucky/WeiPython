use crate::domain::models::{AppSettings, CondaEnvironment, EnvironmentTarget, OperationResult, Overview, Package, SetupStatus, VirtualEnvironment};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CondaCreateRequest {
    pub name: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    pub source_name: Option<String>,
    pub target_python_version: Option<String>,
    #[serde(default = "default_true")]
    pub clone_python: bool,
    #[serde(default = "default_true")]
    pub clone_packages: bool,
    pub python_version: Option<String>,
    pub channel: Option<String>,
    #[serde(default)]
    pub packages: Vec<String>,
}

fn default_mode() -> String { "python".into() }
fn default_true() -> bool { true }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CondaExportRequest { pub name: String, pub path: String }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CondaImportRequest { pub path: String, pub name: Option<String> }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CondaExportAllRequest { pub directory: String }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenvCreateRequest { pub name: String, pub target_path: String, pub python_path: Option<String>, pub manager: Option<String> }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenvFileRequest { pub environment_path: String, pub file_path: String }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageActionRequest {
    pub target: EnvironmentTarget,
    pub action: String,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub index_url: Option<String>,
    pub requirements_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    pub install_path: String,
}

#[tauri::command]
pub async fn get_overview(force_refresh: Option<bool>) -> Result<Overview, String> {
    if force_refresh.unwrap_or(false) { crate::services::invalidate_inventory(); }
    crate::services::system_service::get_overview().await
}

#[tauri::command]
pub fn get_active_processes() -> Vec<crate::services::process_service::ActiveProcess> { crate::services::process_service::active_processes() }

#[tauri::command]
pub async fn discover_python_versions(force_refresh: Option<bool>) -> Result<Vec<String>, String> {
    if force_refresh.unwrap_or(false) { crate::services::system_service::invalidate_cache(); }
    Ok(crate::services::system_service::discover_python_versions().await)
}

#[tauri::command]
pub async fn can_upgrade_system_python() -> bool { cfg!(windows) && crate::services::process_service::resolve_program("winget").await.is_some() }

#[tauri::command]
pub fn start_uninstall_python(path: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("python-uninstall", "正在卸载选中的 Python", async move {
        crate::services::system_service::uninstall_python(path).await
    })
}

#[tauri::command]
pub fn start_upgrade_python(path: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("python-upgrade", "正在升级系统 Python", async move {
        crate::services::system_service::upgrade_python(path).await
    })
}


#[tauri::command]
pub async fn get_settings() -> Result<AppSettings, String> { crate::services::storage_service::read_settings().await }

#[tauri::command]
pub async fn save_settings(settings: serde_json::Value) -> Result<AppSettings, String> { crate::services::storage_service::update_settings(settings).await }

#[tauri::command]
pub async fn save_wallpaper(bytes: Vec<u8>) -> Result<String, String> { crate::services::storage_service::save_wallpaper(bytes).await }

#[tauri::command]
pub async fn read_wallpaper(path: String) -> Result<tauri::ipc::Response, String> {
    Ok(tauri::ipc::Response::new(crate::services::storage_service::read_wallpaper(path).await?))
}

#[tauri::command]
pub async fn get_setup_status() -> Result<SetupStatus, String> { Ok(crate::services::setup_service::status().await) }

#[tauri::command]
pub fn maintenance_startup() -> bool {
    std::env::args_os().nth(1).is_some_and(|arg| arg == "--maintenance")
}

#[tauri::command]
pub async fn open_admin_maintenance() -> Result<(), String> {
    #[cfg(not(windows))]
    return Err("请使用有写入权限的账号运行。".into());
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::core::w;
        use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        if unsafe { IsUserAnAdmin() } != 0 {
            return Err("当前已是管理员，请检查 base 目录权限。".into());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        // Only launch this executable with a fixed navigation flag. No automatic upgrade.
        let result = unsafe {
            ShellExecuteW(std::ptr::null_mut(), w!("runas"), path.as_ptr(), w!("--maintenance"),
                std::ptr::null(), SW_SHOWNORMAL)
        } as isize;
        if result <= 32 {
            return Err("未获得管理员授权或无法打开管理员窗口，未执行升级。".into());
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn initialize_environment(install_path: String) -> Result<OperationResult, String> { crate::services::setup_service::initialize(install_path).await }

#[tauri::command]
pub fn start_initialize_environment(request: SetupRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("miniconda-install", "正在安装 Miniconda", async move {
        crate::services::setup_service::initialize(request.install_path).await
    })
}

#[tauri::command]
pub fn get_operation_task(task_id: String) -> Result<crate::services::task_service::TaskSnapshot, String> {
    crate::services::task_service::snapshot(&task_id).ok_or_else(|| "任务不存在或已过期".into())
}

#[tauri::command]
pub fn cancel_operation_task(task_id: String) -> Result<(), String> { crate::services::task_service::cancel(&task_id) }

#[tauri::command]
pub async fn list_conda_environments(force_refresh: Option<bool>) -> Result<Vec<CondaEnvironment>, String> {
    if force_refresh.unwrap_or(false) { crate::services::conda_service::invalidate_cache(); }
    crate::services::conda_service::list().await
}

#[tauri::command]
pub async fn create_conda_environment(request: CondaCreateRequest) -> Result<OperationResult, String> {
    crate::services::conda_service::create(request.name, request.mode, request.source_name, request.target_python_version, request.clone_python, request.clone_packages, request.python_version, request.channel, request.packages).await
}

#[tauri::command]
pub async fn delete_conda_environment(name: String) -> Result<OperationResult, String> { crate::services::conda_service::remove(name).await }

#[tauri::command]
pub async fn export_conda_environment(request: CondaExportRequest) -> Result<OperationResult, String> { crate::services::conda_service::export(request.name, request.path).await }

#[tauri::command]
pub fn get_default_conda_export_path(name: String) -> String { crate::services::conda_service::default_export_file(&name) }

#[tauri::command]
pub fn get_default_conda_export_directory() -> String { crate::services::conda_service::default_export_directory() }

#[tauri::command]
pub fn get_default_virtual_environment_directory() -> String { crate::services::venv_service::default_directory() }

#[tauri::command]
pub async fn get_uv_path() -> Option<String> { crate::services::uv_service::path().await }

#[tauri::command]
pub async fn get_uv_paths() -> Vec<String> { crate::services::uv_service::paths().await }

#[tauri::command]
pub async fn get_uv_python_installations() -> Vec<crate::domain::models::UvPythonInstallation> { crate::services::uv_service::python_installations().await }

#[tauri::command]
pub fn start_install_uv(version: Option<String>, install_directory: Option<String>) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("uv-install", "正在安装 uv", async {
        crate::services::uv_service::install(version, install_directory).await
    })
}

#[tauri::command]
pub async fn get_uv_version(path: Option<String>) -> Option<String> { crate::services::uv_service::version(path).await }

#[tauri::command]
pub async fn get_uv_default_directory() -> String { crate::services::uv_service::default_directory().await }

#[tauri::command]
pub fn start_uninstall_uv(path: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("uv-uninstall", "正在卸载 uv", async {
        crate::services::uv_service::uninstall(path).await
    })
}

#[tauri::command]
pub async fn export_all_conda_environments(request: CondaExportAllRequest) -> Result<OperationResult, String> { crate::services::conda_service::export_all(request.directory).await }

#[tauri::command]
pub async fn upgrade_conda() -> Result<OperationResult, String> { crate::services::conda_service::upgrade_conda().await }

#[tauri::command]
pub async fn accept_conda_tos() -> Result<OperationResult, String> { crate::services::conda_service::accept_conda_tos().await }

#[tauri::command]
pub fn start_upgrade_conda() -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-upgrade", "正在升级 Conda 核心", async {
        crate::services::conda_service::upgrade_conda().await
    })
}

#[tauri::command]
pub async fn import_conda_environment(request: CondaImportRequest) -> Result<OperationResult, String> { crate::services::conda_service::import(request.path, request.name).await }

#[tauri::command]
pub async fn search_conda_python_versions(version: String, channel: String) -> Result<Vec<String>, String> { crate::services::conda_service::search_python(version, channel).await }

#[tauri::command]
pub async fn refresh_conda_python_versions(version: String, channel: String) -> Result<Vec<String>, String> { crate::services::conda_service::refresh_python(version, channel).await }

#[tauri::command]
pub async fn upgrade_conda_python(name: String, version: String, channel: String) -> Result<OperationResult, String> { crate::services::conda_service::upgrade_python(name, version, channel).await }

#[tauri::command]
pub fn start_upgrade_conda_python(name: String, version: String, channel: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("python-upgrade", "正在升级 Conda 环境 Python", async move {
        crate::services::conda_service::upgrade_python(name, version, channel).await
    })
}

#[tauri::command]
pub async fn list_virtual_environments(last_directory: Option<String>, force_refresh: Option<bool>) -> Result<Vec<VirtualEnvironment>, String> {
    if force_refresh.unwrap_or(false) { crate::services::venv_service::invalidate_cache(); }
    Ok(crate::services::venv_service::list(last_directory).await)
}

#[tauri::command]
pub async fn create_virtual_environment(request: VenvCreateRequest) -> Result<OperationResult, String> { crate::services::venv_service::create(request.name, request.target_path, request.python_path, request.manager).await }

#[tauri::command]
pub fn start_export_uv_environment(request: VenvFileRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("uv-export", "正在导出 uv 环境依赖", async move {
        crate::services::venv_service::export_uv(request.environment_path, request.file_path).await
    })
}

#[tauri::command]
pub fn start_uninstall_uv_python(path: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("uv-python-uninstall", "正在卸载 uv Python", async move {
        crate::services::uv_service::uninstall_python(path).await
    })
}

#[tauri::command]
pub fn start_import_uv_environment(request: VenvFileRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("uv-import", "正在导入 uv 环境依赖", async move {
        crate::services::venv_service::import_uv(request.environment_path, request.file_path).await
    })
}

#[tauri::command]
pub async fn delete_virtual_environment(path: String) -> Result<OperationResult, String> {
    let result = crate::services::venv_service::remove(path).await;
    crate::services::invalidate_inventory();
    result
}

#[tauri::command]
pub async fn list_packages(target: EnvironmentTarget) -> Result<Vec<Package>, String> { crate::services::package_service::list(target).await }

#[tauri::command]
pub async fn package_action(request: PackageActionRequest) -> Result<OperationResult, String> {
    crate::services::package_service::execute(request.target, request.action, request.package_name, request.package_version, request.index_url, request.requirements_path).await
}

#[tauri::command]
pub fn start_package_action(request: PackageActionRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("package", "正在执行包管理操作", async move {
        crate::services::package_service::execute(request.target, request.action, request.package_name, request.package_version, request.index_url, request.requirements_path).await
    })
}

#[tauri::command]
pub fn start_create_conda_environment(request: CondaCreateRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-create", "准备创建 Conda 环境", async move {
        create_conda_environment(request).await
    })
}

#[tauri::command]
pub fn start_delete_conda_environment(name: String) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-delete", "正在删除 Conda 环境", async move { delete_conda_environment(name).await })
}

#[tauri::command]
pub fn start_export_conda_environment(request: CondaExportRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-export", "正在导出 Conda 环境", async move { export_conda_environment(request).await })
}

#[tauri::command]
pub fn start_export_all_conda_environments(request: CondaExportAllRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-export", "正在导出全部 Conda 环境", async move { export_all_conda_environments(request).await })
}

#[tauri::command]
pub fn start_import_conda_environment(request: CondaImportRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("conda-import", "正在导入 Conda 环境", async move { import_conda_environment(request).await })
}

#[tauri::command]
pub fn start_create_virtual_environment(request: VenvCreateRequest) -> crate::services::task_service::TaskSnapshot {
    crate::services::task_service::cleanup();
    crate::services::task_service::start("venv-create", "准备创建虚拟环境", async move { create_virtual_environment(request).await })
}
