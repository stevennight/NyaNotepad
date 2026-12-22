use nyanotepad_core::session::UpdateChannel;
use reqwest::header::{ACCEPT, HeaderValue};
use semver::Version;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GITHUB_API_ACCEPT: &str = "application/vnd.github+json";
const MAX_RELEASE_METADATA_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: u64 = 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
const APPLY_UPDATE_FLAG: &str = "--apply-update";

#[cfg(windows)]
const PRODUCT_NAME: &str = "NyaNotepad";

pub fn app_version() -> &'static str {
    option_env!("NYANOTEPAD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

pub fn update_repository() -> &'static str {
    option_env!("NYANOTEPAD_UPDATE_REPOSITORY").unwrap_or("NyaToriStudio/NyaNotepad")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateSupportReason {
    DevelopmentBuild,
    PortableMode,
    NotInstalled,
    #[allow(dead_code)]
    UnsupportedPlatform,
}

impl UpdateSupportReason {
    pub fn description(self) -> &'static str {
        match self {
            Self::DevelopmentBuild => "当前为开发构建，仅支持检查版本与跳转 Release 页面",
            Self::PortableMode => "当前为便携模式，请前往 Release 页面手动下载更新",
            Self::NotInstalled => {
                #[cfg(target_os = "macos")]
                {
                    "请先将 NyaNotepad.app 拖入可写的「应用程序」目录后再使用静默更新"
                }
                #[cfg(windows)]
                {
                    "当前为免安装便携副本，静默更新仅适用于安装包安装的版本"
                }
                #[cfg(not(any(target_os = "macos", windows)))]
                {
                    "当前副本未通过安装包安装，仅支持跳转 Release 页面下载"
                }
            }
            Self::UnsupportedPlatform => "当前平台暂不支持自动静默安装，可点击打开 Release 下载",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate {
        current_version: String,
        channel: UpdateChannel,
        support_reason: Option<UpdateSupportReason>,
    },
    Available {
        current_version: String,
        latest_version: String,
        channel: UpdateChannel,
        release_name: String,
        release_notes: String,
        published_at: String,
        release_url: String,
        can_auto_update: bool,
        support_reason: Option<UpdateSupportReason>,
    },
}

#[derive(Clone, Debug, serde::Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct GitHubRelease {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    html_url: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubReleaseAsset>,
}

/// Handle `--version` / `-V` and detached `--apply-update` helper invocations
/// BEFORE Iced initializes any GUI window.
pub fn handle_cli_flags() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first()?.as_str();
    if first == "--version" || first == "-V" {
        println!("NyaNotepad {}", app_version());
        return Some(0);
    }
    if first == APPLY_UPDATE_FLAG {
        return Some(run_apply_update_helper(&args[1..]));
    }
    None
}

pub fn automatic_update_support_reason(
    current_version: &str,
    is_portable: bool,
) -> Option<UpdateSupportReason> {
    if let Some(reason) = version_support_reason(current_version, cfg!(debug_assertions)) {
        return Some(reason);
    }
    if is_portable {
        return Some(UpdateSupportReason::PortableMode);
    }

    #[cfg(windows)]
    {
        if !windows_installed_copy_matches_executable() {
            return Some(UpdateSupportReason::NotInstalled);
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        if current_macos_app_bundle().is_none() {
            return Some(UpdateSupportReason::NotInstalled);
        }
        None
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Some(UpdateSupportReason::UnsupportedPlatform)
    }
}

pub async fn check_for_updates(
    current_version: &str,
    repository: &str,
    channel: UpdateChannel,
    is_portable: bool,
) -> Result<UpdateCheckResult, String> {
    let support_reason = automatic_update_support_reason(current_version, is_portable);
    let release = fetch_latest_release(repository, channel, false).await?;
    classify_update(current_version, repository, &release, channel, support_reason)
}

pub async fn download_and_launch_update(
    current_version: &str,
    repository: &str,
    requested_version: &str,
    channel: UpdateChannel,
    is_portable: bool,
    updates_root: &Path,
) -> Result<(), String> {
    if let Some(reason) = automatic_update_support_reason(current_version, is_portable) {
        return Err(reason.description().to_string());
    }

    let current = parse_version(current_version, "当前应用版本")?;
    let requested = parse_channel_version(requested_version, "目标更新版本", channel)?;
    if requested <= current {
        return Err("目标版本并不比当前已安装版本更新。".to_string());
    }

    let release = fetch_latest_release(repository, channel, true).await?;
    let latest = release_version(&release, channel)?;
    if latest != requested {
        return Err("所选版本已不是最新的 GitHub Release，请重新检查更新。".to_string());
    }

    let (installer_asset, checksum_asset) = validate_release_assets(repository, &release)?;
    let checksum_bytes = download_bytes(
        &checksum_asset.browser_download_url,
        MAX_CHECKSUM_BYTES,
        "SHA256SUMS 校验文件",
    )
    .await?;
    let checksum_text = std::str::from_utf8(&checksum_bytes)
        .map_err(|_| "GitHub Release 中的 SHA256SUMS 不是有效的 UTF-8 文本。".to_string())?;
    let expected_checksum = checksum_for_file(checksum_text, &installer_asset.name)
        .ok_or_else(|| format!("SHA256SUMS 中缺少 {} 的校验值。", installer_asset.name))?;

    let update_dir = updates_root.join(latest.to_string());
    fs::create_dir_all(&update_dir)
        .map_err(|e| format!("无法创建更新缓存目录: {e}"))?;

    let installer_path =
        download_installer(installer_asset, &expected_checksum, &update_dir, &latest).await?;

    launch_silent_updater(&installer_path, &latest.to_string())
}

pub fn open_external_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("无效的链接地址: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("仅允许打开 HTTPS 链接。".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("无法打开浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(url)
            .spawn()
            .map_err(|e| format!("无法打开浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("无法打开浏览器: {e}"))?;
        Ok(())
    }
}

fn classify_update(
    current_version: &str,
    repository: &str,
    release: &GitHubRelease,
    channel: UpdateChannel,
    support_reason: Option<UpdateSupportReason>,
) -> Result<UpdateCheckResult, String> {
    let current = parse_version(current_version, "当前应用版本")?;
    let latest = release_version(release, channel)?;

    if latest <= current {
        return Ok(UpdateCheckResult::UpToDate {
            current_version: current_version.to_string(),
            channel,
            support_reason,
        });
    }

    let release_url = release
        .html_url
        .as_deref()
        .filter(|u| u.starts_with("https://github.com/"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{repository}/releases/tag/{}", release.tag_name));

    let can_auto_update = support_reason.is_none()
        && (release.assets.is_empty() || select_platform_installer(&release.assets).is_ok());

    Ok(UpdateCheckResult::Available {
        current_version: current_version.to_string(),
        latest_version: latest.to_string(),
        channel,
        release_name: release
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&release.tag_name)
            .trim()
            .to_string(),
        release_notes: truncate_text(release.body.as_deref().unwrap_or_default().trim(), 3_000),
        published_at: release.published_at.clone().unwrap_or_default(),
        release_url,
        can_auto_update,
        support_reason,
    })
}

fn version_support_reason(
    current_version: &str,
    debug_build: bool,
) -> Option<UpdateSupportReason> {
    if debug_build {
        return Some(UpdateSupportReason::DevelopmentBuild);
    }
    if parse_version(current_version, "当前应用版本").is_err() {
        return Some(UpdateSupportReason::DevelopmentBuild);
    }
    None
}

fn parse_version(value: &str, label: &str) -> Result<Version, String> {
    let trimmed = value.trim().strip_prefix('v').unwrap_or(value.trim());
    let version = Version::parse(trimmed).map_err(|e| format!("{label}格式无效: {e}"))?;
    if !version.build.is_empty() {
        return Err(format!("{label}不能包含 build metadata。"));
    }
    Ok(version)
}

fn parse_stable_version(value: &str, label: &str) -> Result<Version, String> {
    let version = parse_version(value, label)?;
    if !version.pre.is_empty() {
        return Err(format!("{label}不是正式版语义化版本号。"));
    }
    Ok(version)
}

fn parse_channel_version(
    value: &str,
    label: &str,
    channel: UpdateChannel,
) -> Result<Version, String> {
    match channel {
        UpdateChannel::Stable => parse_stable_version(value, label),
        UpdateChannel::Beta => parse_version(value, label),
    }
}

async fn fetch_latest_release(
    repository: &str,
    channel: UpdateChannel,
    resolve_fallback_assets: bool,
) -> Result<GitHubRelease, String> {
    match channel {
        UpdateChannel::Stable => {
            fetch_latest_stable_release(repository, resolve_fallback_assets).await
        }
        UpdateChannel::Beta => fetch_latest_beta_release(repository).await,
    }
}

async fn fetch_latest_stable_release(
    repository: &str,
    resolve_fallback_assets: bool,
) -> Result<GitHubRelease, String> {
    match fetch_latest_release_metadata(repository).await {
        Ok(release) => Ok(release),
        Err(api_error) => {
            let mut release = fetch_latest_release_from_web(repository)
                .await
                .map_err(|web_error| {
                    format!("无法获取最新 GitHub Release（API: {api_error}；网页回退: {web_error}）")
                })?;
            if resolve_fallback_assets {
                release.assets = fetch_release_assets_from_checksum(repository, &release.tag_name)
                    .await
                    .map_err(|e| format!("无法从 SHA256SUMS 解析安装包列表: {e}"))?;
            }
            Ok(release)
        }
    }
}

async fn fetch_latest_beta_release(repository: &str) -> Result<GitHubRelease, String> {
    validate_repository(repository)?;
    let url = format!("https://api.github.com/repos/{repository}/releases?per_page=30");
    let response = successful_get(
        &url,
        GITHUB_API_ACCEPT,
        "获取 GitHub Release 列表",
        true,
        Duration::from_secs(12),
    )
    .await?;
    let bytes = response_bytes(
        response,
        MAX_RELEASE_METADATA_BYTES,
        "GitHub Release 列表",
    )
    .await?;
    let releases: Vec<GitHubRelease> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("GitHub 返回了无效的 Release 列表: {e}"))?;
    select_latest_beta_release(releases)
}

fn select_latest_beta_release(releases: Vec<GitHubRelease>) -> Result<GitHubRelease, String> {
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let ver = release_version(&r, UpdateChannel::Beta).ok()?;
            Some((ver, r))
        })
        .max_by(|(l, _), (r, _)| l.cmp(r))
        .map(|(_, r)| r)
        .ok_or_else(|| "未找到可用的测试版或正式版 GitHub Release。".to_string())
}

async fn fetch_latest_release_metadata(repository: &str) -> Result<GitHubRelease, String> {
    validate_repository(repository)?;
    let url = format!("https://api.github.com/repos/{repository}/releases/latest");
    let response = successful_get(
        &url,
        GITHUB_API_ACCEPT,
        "获取最新 GitHub Release 元数据",
        true,
        Duration::from_secs(12),
    )
    .await?;
    let bytes = response_bytes(
        response,
        MAX_RELEASE_METADATA_BYTES,
        "GitHub Release 元数据",
    )
    .await?;
    let release: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|e| format!("GitHub 返回了无效的 Release 元数据: {e}"))?;
    if release.draft || release.prerelease {
        return Err("GitHub 返回了草稿或预发布版本。".to_string());
    }
    Ok(release)
}

async fn fetch_release_assets_from_checksum(
    repository: &str,
    tag_name: &str,
) -> Result<Vec<GitHubReleaseAsset>, String> {
    let checksum_url =
        format!("https://github.com/{repository}/releases/download/{tag_name}/SHA256SUMS");
    let checksum_bytes =
        download_bytes(&checksum_url, MAX_CHECKSUM_BYTES, "SHA256SUMS").await?;
    let checksum_text = std::str::from_utf8(&checksum_bytes)
        .map_err(|_| "SHA256SUMS 不是有效的 UTF-8 文本。".to_string())?;
    let mut assets: Vec<GitHubReleaseAsset> = checksum_file_names(checksum_text)
        .into_iter()
        .map(|name| GitHubReleaseAsset {
            browser_download_url: format!(
                "https://github.com/{repository}/releases/download/{tag_name}/{name}"
            ),
            name,
            size: 0,
        })
        .collect();
    if assets.is_empty() {
        return Err("SHA256SUMS 中没有有效的安装包条目。".to_string());
    }
    assets.push(GitHubReleaseAsset {
        name: "SHA256SUMS".to_string(),
        browser_download_url: checksum_url,
        size: checksum_bytes.len() as u64,
    });
    Ok(assets)
}

async fn fetch_latest_release_from_web(repository: &str) -> Result<GitHubRelease, String> {
    validate_repository(repository)?;
    let url = format!("https://github.com/{repository}/releases/latest");
    let response = successful_get(
        &url,
        "text/html",
        "访问 GitHub Release 页面",
        false,
        Duration::from_secs(12),
    )
    .await?;
    release_from_web_url(repository, response.url().as_str())
}

fn release_from_web_url(repository: &str, url: &str) -> Result<GitHubRelease, String> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| format!("GitHub 重定向地址无效: {e}"))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("github.com") {
        return Err("GitHub 重定向到了不受信任的域名。".to_string());
    }
    let repo_parts: Vec<&str> = repository.split('/').collect();
    let path_parts: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.collect())
        .unwrap_or_default();
    if repo_parts.len() != 2
        || path_parts.len() != 5
        || !path_parts[0].eq_ignore_ascii_case(repo_parts[0])
        || !path_parts[1].eq_ignore_ascii_case(repo_parts[1])
        || path_parts[2] != "releases"
        || path_parts[3] != "tag"
    {
        return Err("GitHub 返回了非预期的最新 Release 页面地址。".to_string());
    }
    let tag_name = path_parts[4].to_string();
    let release = GitHubRelease {
        name: Some(tag_name.clone()),
        tag_name,
        body: None,
        published_at: None,
        html_url: Some(url.to_string()),
        draft: false,
        prerelease: false,
        assets: Vec::new(),
    };
    release_version(&release, UpdateChannel::Stable)?;
    Ok(release)
}

fn update_client(use_system_proxy: bool, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("NyaNotepad-Updater/{}", app_version()))
        .connect_timeout(timeout.min(Duration::from_secs(15)))
        .timeout(timeout);
    if !use_system_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("无法初始化更新客户端: {e}"))
}

async fn successful_get(
    url: &str,
    accept: &'static str,
    label: &str,
    github_api: bool,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let mut failures = Vec::new();
    for (use_system_proxy, mode) in [(true, "系统代理"), (false, "直连")] {
        let client = match update_client(use_system_proxy, timeout) {
            Ok(c) => c,
            Err(e) => {
                failures.push(format!("{mode}: {e}"));
                continue;
            }
        };
        let mut req = client
            .get(url)
            .header(ACCEPT, HeaderValue::from_static(accept));
        if github_api {
            req = req.header("X-GitHub-Api-Version", "2022-11-28");
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => failures.push(format!("{mode}: HTTP {}", resp.status())),
            Err(e) => failures.push(format!("{mode}: {e}")),
        }
    }
    Err(format!("{label}失败（{}）", failures.join("；")))
}

async fn response_bytes(
    mut response: reqwest::Response,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let status = response.status();
    if !status.is_success() {
        return Err(format!("下载{label}失败: HTTP {status}"));
    }
    if response.content_length().is_some_and(|n| n > max_bytes) {
        return Err(format!("{label}超出允许的大小上限。"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("下载{label}中断: {e}"))?
    {
        if out.len() as u64 + chunk.len() as u64 > max_bytes {
            return Err(format!("{label}超出允许的大小上限。"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn download_bytes(url: &str, max_bytes: u64, label: &str) -> Result<Vec<u8>, String> {
    let resp = successful_get(
        url,
        "application/octet-stream",
        &format!("下载{label}"),
        false,
        Duration::from_secs(10 * 60),
    )
    .await?;
    response_bytes(resp, max_bytes, label).await
}

fn release_version(release: &GitHubRelease, channel: UpdateChannel) -> Result<Version, String> {
    if release.draft {
        return Err("草稿 Release 不能用于更新。".to_string());
    }
    if channel == UpdateChannel::Stable && release.prerelease {
        return Err("正式版通道不接受预发布版本。".to_string());
    }
    let tag_ver = release
        .tag_name
        .strip_prefix('v')
        .ok_or_else(|| "GitHub Release 标签必须以 v 开头。".to_string())?;
    parse_channel_version(tag_ver, "最新 GitHub Release 版本", channel)
}

fn validate_release_assets<'a>(
    repository: &str,
    release: &'a GitHubRelease,
) -> Result<(&'a GitHubReleaseAsset, &'a GitHubReleaseAsset), String> {
    let installer = select_platform_installer(&release.assets)?;
    let checksums = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| "该 GitHub Release 缺少 SHA256SUMS 校验文件。".to_string())?;
    validate_release_asset(repository, installer, MAX_INSTALLER_BYTES)?;
    validate_release_asset(repository, checksums, MAX_CHECKSUM_BYTES)?;
    Ok((installer, checksums))
}

fn select_platform_installer<'a>(
    assets: &'a [GitHubReleaseAsset],
) -> Result<&'a GitHubReleaseAsset, String> {
    #[cfg(windows)]
    {
        select_windows_installer(assets, std::env::consts::ARCH)
            .ok_or_else(|| "最新 Release 中未找到兼容当前架构的 Windows 安装包 (-setup.exe)。".to_string())
    }
    #[cfg(target_os = "macos")]
    {
        select_macos_installer(assets, std::env::consts::ARCH)
            .ok_or_else(|| "最新 Release 中未找到兼容当前架构的 macOS 镜像 (.dmg)。".to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = assets;
        Err("当前平台暂不支持自动静默安装。".to_string())
    }
}

#[cfg(any(windows, test))]
fn select_windows_installer<'a>(
    assets: &'a [GitHubReleaseAsset],
    arch: &str,
) -> Option<&'a GitHubReleaseAsset> {
    let markers: &[&str] = match arch {
        "x86_64" => &["_x64", "_amd64"],
        "aarch64" => &["_arm64", "_aarch64"],
        _ => return None,
    };
    assets.iter().find(|asset| {
        let name = asset.name.to_ascii_lowercase();
        name.starts_with("nyanotepad_")
            && name.ends_with("-setup.exe")
            && markers.iter().any(|m| name.contains(m))
    })
}

#[cfg(any(target_os = "macos", test))]
fn select_macos_installer<'a>(
    assets: &'a [GitHubReleaseAsset],
    arch: &str,
) -> Option<&'a GitHubReleaseAsset> {
    let primary: &[&str] = match arch {
        "aarch64" => &["_arm64", "_aarch64"],
        "x86_64" => &["_x64", "_x86_64", "_amd64"],
        _ => return None,
    };
    let matches_dmg = |asset: &&GitHubReleaseAsset, markers: &[&str]| {
        let name = asset.name.to_ascii_lowercase();
        name.starts_with("nyanotepad_")
            && name.ends_with(".dmg")
            && markers.iter().any(|m| name.contains(m))
    };
    assets
        .iter()
        .find(|a| matches_dmg(a, primary))
        .or_else(|| assets.iter().find(|a| matches_dmg(a, &["_universal"])))
}

fn validate_release_asset(
    repository: &str,
    asset: &GitHubReleaseAsset,
    max_bytes: u64,
) -> Result<(), String> {
    if !is_plain_file_name(&asset.name) {
        return Err("GitHub Release 包含非法的资产文件名。".to_string());
    }
    if asset.size > max_bytes {
        return Err(format!("安装包 {} 体积超出安全上限。", asset.name));
    }
    let expected_prefix =
        format!("https://github.com/{repository}/releases/download/").to_ascii_lowercase();
    if !asset
        .browser_download_url
        .to_ascii_lowercase()
        .starts_with(&expected_prefix)
    {
        return Err(format!(
            "资产 {} 的下载地址不属于已配置的 GitHub 仓库。",
            asset.name
        ));
    }
    Ok(())
}

fn checksum_for_file(checksums: &str, file_name: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let line = line.trim_end_matches('\r');
        if line.len() < 66 {
            return None;
        }
        let hash = &line[..64];
        if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let sep = &line[64..66];
        if sep != "  " && sep != " *" {
            return None;
        }
        (line[66..] == *file_name).then(|| hash.to_ascii_lowercase())
    })
}

fn checksum_file_names(checksums: &str) -> Vec<String> {
    checksums
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let sep = line.get(64..66)?;
            if line.len() < 66
                || !line[..64].bytes().all(|b| b.is_ascii_hexdigit())
                || (sep != "  " && sep != " *")
            {
                return None;
            }
            let name = &line[66..];
            is_plain_file_name(name).then(|| name.to_string())
        })
        .collect()
}

async fn download_installer(
    asset: &GitHubReleaseAsset,
    expected_checksum: &str,
    dir: &Path,
    version: &Version,
) -> Result<PathBuf, String> {
    let lower = asset.name.to_ascii_lowercase();
    let ext = if lower.ends_with(".dmg") {
        "dmg"
    } else if lower.ends_with(".exe") {
        "exe"
    } else {
        return Err("不支持的安装包格式。".to_string());
    };
    let installer_path = unique_installer_path(dir, version, ext)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&installer_path)
        .map_err(|e| format!("无法创建安装包缓存文件: {e}"))?;

    let result = async {
        let mut resp = successful_get(
            &asset.browser_download_url,
            "application/octet-stream",
            "下载更新安装包",
            false,
            Duration::from_secs(10 * 60),
        )
        .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("下载安装包失败: HTTP {status}"));
        }
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_INSTALLER_BYTES)
        {
            return Err("安装包大小超出安全上限。".to_string());
        }

        let mut total = 0u64;
        let mut hasher = Sha256::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("下载安装包中断: {e}"))?
        {
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_INSTALLER_BYTES {
                return Err("安装包大小超出安全上限。".to_string());
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .map_err(|e| format!("写入安装包失败: {e}"))?;
        }
        file.flush().map_err(|e| format!("刷新安装包失败: {e}"))?;
        if total == 0 || (asset.size != 0 && total != asset.size) {
            return Err("下载的安装包大小与 GitHub Release 元数据不匹配。".to_string());
        }
        let actual = format!("{:x}", hasher.finalize());
        if actual != expected_checksum {
            return Err("安装包 SHA-256 校验失败，已自动中止安装。".to_string());
        }
        Ok(())
    }
    .await;

    if let Err(err) = result {
        drop(file);
        let _ = fs::remove_file(&installer_path);
        return Err(err);
    }
    Ok(installer_path)
}

fn unique_installer_path(dir: &Path, version: &Version, ext: &str) -> Result<PathBuf, String> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..8 {
        let candidate = dir.join(format!("NyaNotepad-{version}-{ts}-{attempt}.{ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("无法分配唯一的安装包临时路径。".to_string())
}

fn validate_repository(repository: &str) -> Result<(), String> {
    let mut parts = repository.split('/');
    let owner = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || owner.is_empty()
        || name.is_empty()
        || !owner.chars().all(is_repo_char)
        || !name.chars().all(is_repo_char)
    {
        return Err("配置的 GitHub 更新仓库格式无效。".to_string());
    }
    Ok(())
}

fn is_repo_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 240
        && Path::new(name)
            .file_name()
            .is_some_and(|file_name| file_name == name)
}

fn truncate_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn parse_version_output(output: &str) -> Option<Version> {
    let mut fields = output.split_whitespace();
    let _app = fields.next()?;
    let ver = fields.next()?;
    parse_version(ver, "version").ok()
}

// ============================================================================
// Detached Silent Updater Helper (`--apply-update`)
// ============================================================================

struct ApplyOptions {
    installer: PathBuf,
    target: PathBuf,
    version: String,
    wait_pid: u32,
    work_dir: PathBuf,
}

fn parse_apply_options(args: &[String]) -> Result<ApplyOptions, String> {
    let mut installer = None;
    let mut target = None;
    let mut version = None;
    let mut wait_pid: u32 = 0;
    let mut work_dir = None;

    let mut i = 0;
    while i < args.len() {
        let key = args[i].as_str();
        let val = args
            .get(i + 1)
            .ok_or_else(|| format!("missing value for {key}"))?;
        match key {
            "--installer" => installer = Some(PathBuf::from(val)),
            "--target" => target = Some(PathBuf::from(val)),
            "--version" => version = Some(val.clone()),
            "--wait-pid" => {
                wait_pid = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --wait-pid: {val}"))?;
            }
            "--work-dir" => work_dir = Some(PathBuf::from(val)),
            other => return Err(format!("unknown option: {other}")),
        }
        i += 2;
    }

    let installer = installer.ok_or("missing --installer")?;
    let target = target.ok_or("missing --target")?;
    let version = version.ok_or("missing --version")?;
    let work_dir = work_dir.unwrap_or_else(|| {
        installer
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });
    Ok(ApplyOptions {
        installer,
        target,
        version,
        wait_pid,
        work_dir,
    })
}

fn append_update_log(work_dir: &Path, line: &str) {
    let _ = fs::create_dir_all(work_dir);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(work_dir.join("update.log"))
    {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(f, "[{ts}] {line}");
    }
}

fn run_apply_update_helper(args: &[String]) -> i32 {
    let opts = match parse_apply_options(args) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("apply-update argument error: {err}");
            return 2;
        }
    };
    append_update_log(
        &opts.work_dir,
        &format!(
            "starting silent update target={} version={} wait_pid={}",
            opts.target.display(),
            opts.version,
            opts.wait_pid
        ),
    );
    match apply_update_platform(&opts) {
        Ok(()) => {
            append_update_log(
                &opts.work_dir,
                &format!("silent update succeeded version={}", opts.version),
            );
            0
        }
        Err(err) => {
            append_update_log(&opts.work_dir, &format!("silent update failed: {err}"));
            1
        }
    }
}

// ----------------------------------------------------------------------------
// macOS Silent Update (.dmg -> .app atomic swap with backup & rollback)
// ----------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn current_macos_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app_bundle = find_enclosing_macos_app_bundle(&exe)?;
    if is_unwritable_macos_app_location(&app_bundle) {
        return None;
    }
    let parent = app_bundle.parent()?;
    dir_is_writable(parent).then_some(app_bundle)
}

#[cfg(any(target_os = "macos", test))]
fn find_enclosing_macos_app_bundle(executable: &Path) -> Option<PathBuf> {
    let macos_dir = executable.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app_bundle = contents_dir.parent()?;
    let is_app = app_bundle
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"));
    is_app.then(|| app_bundle.to_path_buf())
}

#[cfg(any(target_os = "macos", test))]
fn is_unwritable_macos_app_location(app_bundle: &Path) -> bool {
    let text = app_bundle.to_string_lossy();
    text.starts_with("/Volumes/") || text.contains("/AppTranslocation/")
}

#[cfg(target_os = "macos")]
fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".nyanotepad-write-probe-{}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn launch_silent_updater(installer_path: &Path, target_version: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let target_app = current_macos_app_bundle()
        .ok_or_else(|| "未找到可写的已安装 NyaNotepad.app 应用包。".to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let work_dir = installer_path
        .parent()
        .ok_or_else(|| "无法确定更新工作目录。".to_string())?;
    let helper_path = work_dir.join("NyaNotepad-updater");
    fs::copy(&exe, &helper_path).map_err(|e| format!("无法准备更新助手程序: {e}"))?;
    fs::set_permissions(&helper_path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("无法设置更新助手执行权限: {e}"))?;

    let mut cmd = Command::new(&helper_path);
    cmd.arg(APPLY_UPDATE_FLAG)
        .arg("--installer")
        .arg(installer_path)
        .arg("--target")
        .arg(&target_app)
        .arg("--version")
        .arg(target_version)
        .arg("--wait-pid")
        .arg(std::process::id().to_string())
        .arg("--work-dir")
        .arg(work_dir)
        .current_dir(work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    cmd.spawn()
        .map_err(|e| format!("无法启动 macOS 静默更新助手: {e}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn apply_update_platform(opts: &ApplyOptions) -> Result<(), String> {
    let app_bundle = &opts.target;
    let info_plist = app_bundle.join("Contents/Info.plist");
    let app_bin = app_bundle.join("Contents/MacOS/nyanotepad");
    if app_bundle.extension().and_then(|e| e.to_str()) != Some("app")
        || !info_plist.is_file()
        || !app_bin.is_file()
    {
        wait_pid_macos(opts.wait_pid, Duration::from_secs(30));
        let _ = relaunch_macos_app(app_bundle);
        return Err(format!("refusing to update non-app bundle {}", app_bundle.display()));
    }

    wait_pid_macos(opts.wait_pid, Duration::from_secs(30));

    let backup = opts.work_dir.join("backup.app");
    let _ = fs::remove_dir_all(&backup);
    ditto_copy(app_bundle, &backup).map_err(|e| {
        let _ = relaunch_macos_app(app_bundle);
        format!("backup existing app failed: {e}")
    })?;

    if let Err(err) = install_from_dmg_macos(&opts.installer, app_bundle, &opts.work_dir, &opts.version) {
        append_update_log(&opts.work_dir, &format!("DMG install failed, restoring backup: {err}"));
        let _ = replace_macos_app_bundle(&backup, app_bundle);
        let _ = relaunch_macos_app(app_bundle);
        return Err(err);
    }

    let _ = fs::remove_dir_all(&backup);
    let _ = fs::remove_file(&opts.installer);
    relaunch_macos_app(app_bundle)
}

#[cfg(target_os = "macos")]
fn wait_pid_macos(pid: u32, timeout: Duration) {
    if pid == 0 {
        return;
    }
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        let alive = Command::new("/bin/kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(target_os = "macos")]
fn ditto_copy(src: &Path, dst: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(dst);
    let out = Command::new("/usr/bin/ditto")
        .arg(src)
        .arg(dst)
        .output()
        .map_err(|e| format!("run ditto: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn replace_macos_app_bundle(src_app: &Path, dst_app: &Path) -> Result<(), String> {
    let parent = dst_app.parent().ok_or("missing parent dir for app bundle")?;
    let base = dst_app
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid app bundle name")?;
    let pid = std::process::id();
    let staged = parent.join(format!(".{base}.new.{pid}"));
    let prev = parent.join(format!(".{base}.old.{pid}"));

    let _ = fs::remove_dir_all(&staged);
    let _ = fs::remove_dir_all(&prev);
    ditto_copy(src_app, &staged)?;
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&staged)
        .status();

    if dst_app.exists() {
        fs::rename(dst_app, &prev).map_err(|e| {
            let _ = fs::remove_dir_all(&staged);
            format!("move existing app aside: {e}")
        })?;
    }
    if let Err(e) = fs::rename(&staged, dst_app) {
        let _ = fs::rename(&prev, dst_app);
        let _ = fs::remove_dir_all(&staged);
        return Err(format!("swap staged app bundle: {e}"));
    }
    let _ = fs::remove_dir_all(&prev);
    Ok(())
}

#[cfg(target_os = "macos")]
fn install_from_dmg_macos(
    dmg_path: &Path,
    dst_app: &Path,
    work_dir: &Path,
    want_version: &str,
) -> Result<(), String> {
    let mnt = work_dir.join(format!("mnt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&mnt);
    fs::create_dir_all(&mnt).map_err(|e| format!("create mount point: {e}"))?;

    let attach = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noverify", "-mountpoint"])
        .arg(&mnt)
        .arg(dmg_path)
        .output()
        .map_err(|e| format!("run hdiutil attach: {e}"))?;
    if !attach.status.success() {
        let _ = fs::remove_dir_all(&mnt);
        return Err(format!(
            "mount DMG failed: {}",
            String::from_utf8_lossy(&attach.stderr).trim()
        ));
    }

    let install_res = (|| -> Result<(), String> {
        let preferred = mnt.join("NyaNotepad.app");
        let src_app = if preferred.is_dir() {
            preferred
        } else {
            fs::read_dir(&mnt)
                .map_err(|e| format!("read mount dir: {e}"))?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.is_dir() && p.extension().and_then(|e| e.to_str()) == Some("app"))
                .ok_or("no .app bundle found inside DMG")?
        };
        verify_installed_version(&src_app.join("Contents/MacOS/nyanotepad"), want_version)?;
        replace_macos_app_bundle(&src_app, dst_app)?;
        verify_installed_version(&dst_app.join("Contents/MacOS/nyanotepad"), want_version)
    })();

    let _ = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-force"])
        .arg(&mnt)
        .status();
    let _ = fs::remove_dir_all(&mnt);
    install_res
}

#[cfg(target_os = "macos")]
fn relaunch_macos_app(app_bundle: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/open")
        .args(["-n", "-a"])
        .arg(app_bundle)
        .output()
        .map_err(|e| format!("relaunch app: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

// ----------------------------------------------------------------------------
// Windows Silent Update (UAC elevated helper -> silent NSIS /S /D= -> relaunch)
// ----------------------------------------------------------------------------

#[cfg(windows)]
fn windows_installed_copy_matches_executable() -> bool {
    use winreg::RegKey;
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };

    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    let uninstall_path = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let root = RegKey::predef(hive);
            let Ok(entries) = root.open_subkey_with_flags(uninstall_path, KEY_READ | view) else {
                continue;
            };
            for key_name in entries.enum_keys().filter_map(Result::ok) {
                let Ok(entry) = entries.open_subkey_with_flags(&key_name, KEY_READ | view) else {
                    continue;
                };
                let display_name = entry
                    .get_value::<String, _>("DisplayName")
                    .unwrap_or_default();
                if !display_name.trim().eq_ignore_ascii_case(PRODUCT_NAME) {
                    continue;
                }
                let install_loc = entry.get_value::<String, _>("InstallLocation").ok();
                let display_icon = entry.get_value::<String, _>("DisplayIcon").ok();
                if registry_entry_matches_executable(
                    &current_exe,
                    install_loc.as_deref(),
                    display_icon.as_deref(),
                ) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(any(windows, test))]
fn registry_entry_matches_executable(
    executable: &Path,
    install_location: Option<&str>,
    display_icon: Option<&str>,
) -> bool {
    let exe_norm = normalize_windows_path(executable);
    if let Some(loc) = install_location
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let loc_norm = normalize_windows_path(Path::new(loc));
        if exe_norm == loc_norm || exe_norm.starts_with(&format!("{loc_norm}\\")) {
            return true;
        }
    }
    display_icon
        .and_then(display_icon_path)
        .is_some_and(|icon| normalize_windows_path(Path::new(icon)) == exe_norm)
}

#[cfg(any(windows, test))]
fn display_icon_path(value: &str) -> Option<&str> {
    let value = value.trim();
    if let Some(quoted) = value.strip_prefix('"') {
        return quoted.split_once('"').map(|(p, _)| p);
    }
    value
        .split(',')
        .next()
        .map(str::trim)
        .filter(|p| !p.is_empty())
}

#[cfg(any(windows, test))]
fn normalize_windows_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

#[cfg(windows)]
fn launch_silent_updater(installer_path: &Path, target_version: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let app_dir = exe
        .parent()
        .ok_or_else(|| "无法确定安装目录。".to_string())?;
    let work_dir = installer_path
        .parent()
        .ok_or_else(|| "无法确定更新缓存目录。".to_string())?;
    let helper_path = work_dir.join("NyaNotepad-updater.exe");
    fs::copy(&exe, &helper_path).map_err(|e| format!("无法准备更新助手程序: {e}"))?;

    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\\\""));
    let params = format!(
        "{APPLY_UPDATE_FLAG} --installer {} --target {} --version {} --wait-pid {} --work-dir {}",
        quote(&installer_path.to_string_lossy()),
        quote(&app_dir.to_string_lossy()),
        quote(target_version),
        std::process::id(),
        quote(&work_dir.to_string_lossy()),
    );

    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    let verb = to_wide("runas");
    let file = to_wide(&helper_path.to_string_lossy());
    let args = to_wide(&params);
    let dir = to_wide(&work_dir.to_string_lossy());

    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            args.as_ptr(),
            dir.as_ptr(),
            SW_HIDE,
        )
    } as isize;
    if ret <= 32 {
        return Err("未能启动静默更新安装程序（可能取消了管理员授权）。".to_string());
    }
    Ok(())
}

#[cfg(windows)]
fn apply_update_platform(opts: &ApplyOptions) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let app_dir = &opts.target;
    let app_exe = app_dir.join("nyanotepad.exe");
    if !app_exe.is_file() || !app_dir.join("uninstall.exe").is_file() {
        wait_pid_windows(opts.wait_pid, Duration::from_secs(30));
        let _ = relaunch_windows_app(&app_exe);
        return Err(format!("refusing to update non-installed dir {}", app_dir.display()));
    }

    wait_pid_windows(opts.wait_pid, Duration::from_secs(30));

    let backup = opts.work_dir.join("backup");
    let _ = fs::remove_dir_all(&backup);
    copy_dir_recursive(app_dir, &backup).map_err(|e| {
        let _ = relaunch_windows_app(&app_exe);
        format!("backup install dir failed: {e}")
    })?;

    // NSIS requires /D= to be last and unquoted.
    let raw_args = format!("/S /D={}", app_dir.display());
    let install_res = Command::new(&opts.installer)
        .raw_arg(&raw_args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("run silent NSIS installer: {e}"))
        .and_then(|st| {
            if st.success() {
                verify_installed_version(&app_exe, &opts.version)
            } else {
                Err(format!("silent NSIS exited with {:?}", st.code()))
            }
        });

    if let Err(err) = install_res {
        append_update_log(&opts.work_dir, &format!("NSIS install failed, restoring backup: {err}"));
        for _ in 0..5 {
            if copy_dir_recursive(&backup, app_dir).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let _ = relaunch_windows_app(&app_exe);
        return Err(err);
    }

    let _ = fs::remove_dir_all(&backup);
    let _ = fs::remove_file(&opts.installer);
    relaunch_windows_app(&app_exe)
}

#[cfg(windows)]
fn wait_pid_windows(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;

    if pid == 0 {
        return;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, timeout.as_millis() as u32);
            CloseHandle(handle);
        }
    }
}

#[cfg(windows)]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn relaunch_windows_app(exe: &Path) -> Result<(), String> {
    // Launch via explorer.exe so the GUI runs at normal (non-elevated) user integrity.
    Command::new("explorer.exe")
        .arg(exe)
        .spawn()
        .map_err(|e| format!("relaunch via explorer: {e}"))?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn launch_silent_updater(_installer_path: &Path, _target_version: &str) -> Result<(), String> {
    Err("当前平台暂不支持自动静默安装。".to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn apply_update_platform(_opts: &ApplyOptions) -> Result<(), String> {
    Err("silent update helper is only supported on macOS and Windows".to_string())
}

#[cfg(any(target_os = "macos", windows))]
fn verify_installed_version(binary_path: &Path, want_version: &str) -> Result<(), String> {
    let mut cmd = Command::new(binary_path);
    cmd.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("run --version on {}: {e}", binary_path.display()))?;
    if !out.status.success() {
        return Err(format!("--version exited with {:?}", out.status.code()));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let got = parse_version_output(&stdout)
        .ok_or_else(|| format!("unexpected --version output: {}", stdout.trim()))?;
    let want = parse_version(want_version, "expected version")?;
    if got != want {
        return Err(format!("installed version is {got}, expected {want}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> GitHubReleaseAsset {
        asset_for_tag("v0.2.0", name)
    }

    fn asset_for_tag(tag: &str, name: &str) -> GitHubReleaseAsset {
        GitHubReleaseAsset {
            name: name.to_string(),
            browser_download_url: format!(
                "https://github.com/NyaToriStudio/NyaNotepad/releases/download/{tag}/{name}"
            ),
            size: 42,
        }
    }

    fn release(tag_name: &str, draft: bool, prerelease: bool) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag_name.to_string(),
            name: Some(format!("NyaNotepad {tag_name}")),
            body: Some("Release notes".to_string()),
            published_at: Some("2026-12-20T00:00:00Z".to_string()),
            html_url: Some(format!(
                "https://github.com/NyaToriStudio/NyaNotepad/releases/tag/{tag_name}"
            )),
            draft,
            prerelease,
            assets: Vec::new(),
        }
    }

    #[test]
    fn channel_resolution_defaults_from_version() {
        assert_eq!(
            UpdateChannel::resolve_for_version(None, "0.1.2"),
            UpdateChannel::Stable
        );
        assert_eq!(
            UpdateChannel::resolve_for_version(None, "0.2.0-beta.1"),
            UpdateChannel::Beta
        );
        assert_eq!(
            UpdateChannel::resolve_for_version(Some(UpdateChannel::Stable), "0.2.0-beta.1"),
            UpdateChannel::Stable
        );
        assert_eq!(
            UpdateChannel::resolve_for_version(Some(UpdateChannel::Beta), "0.1.2"),
            UpdateChannel::Beta
        );
    }

    #[test]
    fn version_support_rejects_debug_and_invalid_versions() {
        assert_eq!(
            version_support_reason("0.1.2", true),
            Some(UpdateSupportReason::DevelopmentBuild)
        );
        assert_eq!(version_support_reason("0.1.2", false), None);
        assert_eq!(version_support_reason("0.2.0-beta.1", false), None);
        assert_eq!(
            version_support_reason("0.1.2+build.1", false),
            Some(UpdateSupportReason::DevelopmentBuild)
        );
    }

    #[test]
    fn beta_channel_picks_highest_semver_excluding_drafts() {
        let best = select_latest_beta_release(vec![
            release("v0.2.0-beta.2", false, true),
            release("v1.0.0", true, false),
            release("v0.2.0-beta.10", false, true),
            release("v0.1.2", false, false),
        ])
        .unwrap();
        assert_eq!(best.tag_name, "v0.2.0-beta.10");

        let stable_beats_beta = select_latest_beta_release(vec![
            release("v0.2.0-beta.10", false, true),
            release("v0.2.0", false, false),
        ])
        .unwrap();
        assert_eq!(stable_beats_beta.tag_name, "v0.2.0");
    }

    #[test]
    fn classifies_available_and_up_to_date_correctly() {
        let r = release("v0.2.0", false, false);
        assert!(matches!(
            classify_update("0.1.2", "NyaToriStudio/NyaNotepad", &r, UpdateChannel::Stable, None)
                .unwrap(),
            UpdateCheckResult::Available { latest_version, can_auto_update: true, .. }
                if latest_version == "0.2.0"
        ));
        assert!(matches!(
            classify_update(
                "0.2.0",
                "NyaToriStudio/NyaNotepad",
                &r,
                UpdateChannel::Stable,
                None
            )
            .unwrap(),
            UpdateCheckResult::UpToDate { .. }
        ));
        assert!(matches!(
            classify_update(
                "0.1.2",
                "NyaToriStudio/NyaNotepad",
                &r,
                UpdateChannel::Stable,
                Some(UpdateSupportReason::PortableMode),
            )
            .unwrap(),
            UpdateCheckResult::Available { can_auto_update: false, .. }
        ));
    }

    #[test]
    fn validates_web_redirect_and_repository_shapes() {
        let ok = release_from_web_url(
            "NyaToriStudio/NyaNotepad",
            "https://github.com/NyaToriStudio/NyaNotepad/releases/tag/v0.2.0",
        )
        .unwrap();
        assert_eq!(ok.tag_name, "v0.2.0");

        assert!(release_from_web_url(
            "NyaToriStudio/NyaNotepad",
            "https://evil.example/NyaToriStudio/NyaNotepad/releases/tag/v0.2.0",
        )
        .is_err());
        assert!(release_from_web_url(
            "NyaToriStudio/NyaNotepad",
            "https://github.com/other/NyaNotepad/releases/tag/v0.2.0",
        )
        .is_err());
        assert!(validate_repository("NyaToriStudio/NyaNotepad").is_ok());
        assert!(validate_repository("https://github.com/NyaToriStudio/NyaNotepad").is_err());
    }

    #[test]
    fn parses_sha256sums_and_rejects_traversal() {
        let h = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let text = format!("{h}  NyaNotepad_0.2.0_x64-setup.exe\n{h} *NyaNotepad_0.2.0_macos_arm64.dmg\n{h}  ../evil.exe\n");
        assert_eq!(
            checksum_for_file(&text, "NyaNotepad_0.2.0_x64-setup.exe"),
            Some(h.to_string())
        );
        assert_eq!(
            checksum_file_names(&text),
            vec![
                "NyaNotepad_0.2.0_x64-setup.exe".to_string(),
                "NyaNotepad_0.2.0_macos_arm64.dmg".to_string()
            ]
        );
    }

    #[test]
    fn selects_platform_installers_for_macos_and_windows() {
        let assets = vec![
            asset("NyaNotepad_0.2.0_x64-setup.exe"),
            asset("NyaNotepad_0.2.0_windows_x64.zip"),
            asset("NyaNotepad_0.2.0_macos_arm64.dmg"),
            asset("NyaNotepad_0.2.0_macos_universal.dmg"),
        ];
        assert_eq!(
            select_windows_installer(&assets, "x86_64").unwrap().name,
            "NyaNotepad_0.2.0_x64-setup.exe"
        );
        assert_eq!(
            select_macos_installer(&assets, "aarch64").unwrap().name,
            "NyaNotepad_0.2.0_macos_arm64.dmg"
        );
        assert_eq!(
            select_macos_installer(&assets, "x86_64").unwrap().name,
            "NyaNotepad_0.2.0_macos_universal.dmg"
        );
    }

    #[test]
    fn resolves_macos_app_bundle_and_windows_registry_paths() {
        assert_eq!(
            find_enclosing_macos_app_bundle(Path::new(
                "/Applications/NyaNotepad.app/Contents/MacOS/nyanotepad"
            ))
            .as_deref(),
            Some(Path::new("/Applications/NyaNotepad.app"))
        );
        assert!(find_enclosing_macos_app_bundle(Path::new("/usr/local/bin/nyanotepad")).is_none());
        assert!(is_unwritable_macos_app_location(Path::new(
            "/Volumes/NyaNotepad/NyaNotepad.app"
        )));
        assert!(is_unwritable_macos_app_location(Path::new(
            "/private/var/folders/x/AppTranslocation/1/d/NyaNotepad.app"
        )));
        assert!(registry_entry_matches_executable(
            Path::new(r"C:\Program Files\NyaNotepad\nyanotepad.exe"),
            Some(r"C:\Program Files\NyaNotepad"),
            None
        ));
        assert!(registry_entry_matches_executable(
            Path::new(r"C:\Program Files\NyaNotepad\nyanotepad.exe"),
            None,
            Some(r#""C:\Program Files\NyaNotepad\nyanotepad.exe",0"#)
        ));
        assert!(!registry_entry_matches_executable(
            Path::new(r"D:\Portable\NyaNotepad\nyanotepad.exe"),
            Some(r"C:\Program Files\NyaNotepad"),
            None
        ));
    }

    #[test]
    fn parses_cli_version_output() {
        assert_eq!(
            parse_version_output("NyaNotepad 0.2.0\n"),
            Some(Version::new(0, 2, 0))
        );
        assert_eq!(
            parse_version_output("NyaNotepad 0.2.0-beta.1"),
            Some(Version::parse("0.2.0-beta.1").unwrap())
        );
        assert_eq!(parse_version_output("garbage"), None);
    }
}
