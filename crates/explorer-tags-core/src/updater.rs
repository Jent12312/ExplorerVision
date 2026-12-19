use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO_OWNER: &str = "Jent12312";
pub const GITHUB_REPO_NAME: &str = "ExplorerVision";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/Jent12312/ExplorerVision/releases";

const MAX_RELEASE_JSON_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpdateAvailable(ReleaseInfo),
    UpToDate { current: String, latest: String },
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an open WinHTTP handle closed exactly once on drop.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Разбирает строку версии (с опциональным префиксом `v`) на `(major, minor, patch, is_prerelease)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let (core, is_prerelease) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let core = core.split('+').next().unwrap_or(core);
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch, is_prerelease))
}

/// Возвращает `true`, если `latest` новее `current` по SemVer.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    let cur_key = (cur.0, cur.1, cur.2, !cur.3);
    let lat_key = (lat.0, lat.1, lat.2, !lat.3);
    lat_key > cur_key
}

fn summarize_release_notes(raw_body: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw_body.lines() {
        let cleaned = line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '•'])
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        lines.push(cleaned.to_string());
        if lines.len() >= 4 {
            break;
        }
    }
    let joined = lines.join(" / ");
    if joined.chars().count() > 280 {
        let clipped: String = joined.chars().take(277).collect();
        format!("{clipped}...")
    } else {
        joined
    }
}

/// Разбирает JSON ответа GitHub `/repos/<owner>/<repo>/releases/latest`.
pub fn parse_github_release_json(json_str: &str) -> Result<ReleaseInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| format!("Ошибка разбора JSON релиза: {e}"))?;

    let tag_name = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "В ответе GitHub отсутствует tag_name".to_string())?
        .to_string();

    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let title = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tag_name)
        .to_string();
    let notes = val
        .get("body")
        .and_then(|v| v.as_str())
        .map(summarize_release_notes)
        .unwrap_or_default();
    let html_url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(GITHUB_RELEASES_URL)
        .to_string();

    let mut chosen_setup: Option<(String, String, Option<u64>)> = None;
    let mut chosen_any_exe: Option<(String, String, Option<u64>)> = None;

    if let Some(assets) = val.get("assets").and_then(|v| v.as_array()) {
        for asset in assets {
            let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(dl_url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".exe") {
                continue;
            }
            let size = asset.get("size").and_then(|v| v.as_u64());
            let tuple = (dl_url.to_string(), name.to_string(), size);
            if lower.contains("setup") || lower.contains("explorervision") {
                chosen_setup = Some(tuple);
                break;
            }
            if chosen_any_exe.is_none() {
                chosen_any_exe = Some(tuple);
            }
        }
    }

    let (download_url, asset_name, asset_size) = match chosen_setup.or(chosen_any_exe) {
        Some((u, n, s)) => (Some(u), Some(n), s),
        None => (None, None, None),
    };

    Ok(ReleaseInfo {
        version,
        tag_name,
        title,
        notes,
        html_url,
        download_url,
        asset_name,
        asset_size,
    })
}

fn is_allowed_github_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "api.github.com"
        || h == "github.com"
        || h.ends_with(".github.com")
        || h.ends_with(".githubusercontent.com")
}

/// Разбирает HTTPS URL на `(host, port, path_and_query)` и проверяет домен GitHub.
pub fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| "Поддерживаются только HTTPS-ссылки GitHub".to_string())?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p_str)) if !h.is_empty() && p_str.chars().all(|c| c.is_ascii_digit()) => {
            let p: u16 = p_str
                .parse()
                .map_err(|_| "Некорректный порт в URL обновления".to_string())?;
            (h.to_string(), p)
        }
        _ => (authority.to_string(), 443),
    };
    if host.is_empty() || !is_allowed_github_host(&host) {
        return Err(format!("Недопустимый хост обновления: {host}"));
    }
    Ok((host, port, path_and_query))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Проверяет последний релиз ExplorerVision на GitHub Releases через WinHTTP.
pub fn check_for_updates(current_version: &str) -> Result<UpdateCheckOutcome, String> {
    let ua_w = to_wide_null(&format!("ExplorerVision/{APP_VERSION}"));
    let host_w = w!("api.github.com");
    let path_str = format!("/repos/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/latest");
    let path_w = to_wide_null(&path_str);
    let headers_w = to_wide_null("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n");

    // SAFETY: `ua_w` is a valid null-terminated UTF-16 string for `WinHttpOpen`.
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("Не удалось инициализировать WinHTTP".to_string());
    }
    let _session_guard = WinHttpHandle(session);

    // SAFETY: `session` is a valid open WinHTTP session handle.
    unsafe {
        let _ = WinHttpSetTimeouts(session, 8_000, 10_000, 15_000, 20_000);
    }

    // SAFETY: `session` and `host_w` are valid for `WinHttpConnect`.
    let connect = unsafe { WinHttpConnect(session, host_w, 443, 0) };
    if connect.is_null() {
        return Err("Не удалось подключиться к api.github.com".to_string());
    }
    let _connect_guard = WinHttpHandle(connect);

    // SAFETY: `connect` and `path_w` are valid; using HTTPS (`WINHTTP_FLAG_SECURE`).
    let request = unsafe {
        WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if request.is_null() {
        return Err("Не удалось создать запрос WinHTTP".to_string());
    }
    let _req_guard = WinHttpHandle(request);

    // SAFETY: `request` and `headers_w` are valid for the synchronous WinHTTP request/response cycle.
    unsafe {
        WinHttpSendRequest(
            request,
            Some(&headers_w[..headers_w.len() - 1]),
            None,
            0,
            0,
            0,
        )
        .map_err(|e| format!("Ошибка сети: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("Нет ответа от GitHub: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `status_code` is a 4-byte `u32` buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("Ошибка чтения статуса HTTP: {e}"))?;
    }

    if status_code != 200 {
        return Err(format!("GitHub API вернул HTTP {status_code}"));
    }

    let mut body = Vec::with_capacity(16 * 1024);
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let mut avail: u32 = 0;
        // SAFETY: `request` is an open WinHTTP request handle ready for data queries.
        unsafe {
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| format!("Ошибка чтения ответа: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(chunk.len()) as u32;
        let mut read: u32 = 0;
        // SAFETY: `chunk` has capacity `>= to_read`.
        unsafe {
            WinHttpReadData(
                request,
                chunk.as_mut_ptr() as *mut core::ffi::c_void,
                to_read,
                &mut read,
            )
            .map_err(|e| format!("Ошибка загрузки JSON: {e}"))?;
        }
        if read == 0 {
            break;
        }
        if body.len() + (read as usize) > MAX_RELEASE_JSON_BYTES {
            return Err("Слишком большой ответ от GitHub API".to_string());
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }

    let json_str = String::from_utf8(body).map_err(|e| format!("Некорректный UTF-8 от GitHub: {e}"))?;
    let info = parse_github_release_json(&json_str)?;
    if is_newer_version(current_version, &info.version) {
        Ok(UpdateCheckOutcome::UpdateAvailable(info))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current: current_version.trim_start_matches(['v', 'V']).to_string(),
            latest: info.version,
        })
    }
}

fn sanitize_asset_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() || !clean.to_ascii_lowercase().ends_with(".exe") {
        "ExplorerVision_Setup.exe".to_string()
    } else {
        clean
    }
}

/// Скачивает `.exe` установщик релиза в `%TEMP%\ExplorerVision_Updates\` с прогрессом.
pub fn download_update_installer<F>(info: &ReleaseInfo, mut on_progress: F) -> Result<PathBuf, String>
where
    F: FnMut(u64, Option<u64>),
{
    let dl_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| "В релизе не найден установщик (.exe)".to_string())?;
    let (host, port, path_and_query) = parse_https_url(dl_url)?;

    let updates_dir = std::env::temp_dir().join("ExplorerVision_Updates");
    fs::create_dir_all(&updates_dir).map_err(|e| format!("Не удалось создать папку обновлений: {e}"))?;

    let asset_name = sanitize_asset_filename(
        info.asset_name
            .as_deref()
            .unwrap_or("ExplorerVision_Setup.exe"),
    );
    let dest_path = updates_dir.join(&asset_name);
    let part_path = updates_dir.join(format!("{asset_name}.part"));

    let ua_w = to_wide_null(&format!("ExplorerVision/{APP_VERSION}"));
    let host_w = to_wide_null(&host);
    let path_w = to_wide_null(&path_and_query);

    // SAFETY: `ua_w` is a valid null-terminated UTF-16 string.
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("Не удалось инициализировать WinHTTP для загрузки".to_string());
    }
    let _session_guard = WinHttpHandle(session);

    // SAFETY: `session` is valid.
    unsafe {
        let _ = WinHttpSetTimeouts(session, 10_000, 15_000, 30_000, 120_000);
    }

    // SAFETY: `session` and `host_w` are valid.
    let connect = unsafe { WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0) };
    if connect.is_null() {
        return Err(format!("Не удалось подключиться к {host}"));
    }
    let _connect_guard = WinHttpHandle(connect);

    // SAFETY: `connect` and `path_w` are valid; using HTTPS (`WINHTTP_FLAG_SECURE`).
    let request = unsafe {
        WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if request.is_null() {
        return Err("Не удалось открыть запрос загрузки".to_string());
    }
    let _req_guard = WinHttpHandle(request);

    // SAFETY: `request` is valid; WinHTTP automatically follows HTTPS redirects to GitHub CDN.
    unsafe {
        WinHttpSendRequest(request, None, None, 0, 0, 0)
            .map_err(|e| format!("Ошибка отправки запроса загрузки: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("Нет ответа при загрузке файла: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `status_code` is a 4-byte `u32` buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("Ошибка чтения статуса загрузки: {e}"))?;
    }
    if status_code != 200 {
        return Err(format!("Сервер вернул HTTP {status_code} при загрузке"));
    }

    let mut content_len: u32 = 0;
    let mut cl_size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `content_len` is a 4-byte `u32` buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
    let has_cl = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut core::ffi::c_void),
            &mut cl_size,
            std::ptr::null_mut(),
        )
        .is_ok()
    };
    let total_bytes = if has_cl && content_len > 0 {
        Some(content_len as u64)
    } else {
        info.asset_size
    };

    let file = File::create(&part_path).map_err(|e| format!("Не удалось создать файл: {e}"))?;
    let mut writer = BufWriter::new(file);
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut magic = [0u8; 2];
    let mut magic_len = 0usize;
    let mut last_notify = Instant::now() - Duration::from_secs(1);

    loop {
        let mut avail: u32 = 0;
        // SAFETY: `request` is an open WinHTTP request handle.
        unsafe {
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| format!("Ошибка загрузки данных: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        // SAFETY: `buf` has capacity `>= to_read`.
        unsafe {
            WinHttpReadData(
                request,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                to_read,
                &mut read,
            )
            .map_err(|e| format!("Ошибка чтения потока загрузки: {e}"))?;
        }
        if read == 0 {
            break;
        }
        let slice = &buf[..read as usize];
        for &b in slice {
            if magic_len < 2 {
                magic[magic_len] = b;
                magic_len += 1;
            } else {
                break;
            }
        }
        writer
            .write_all(slice)
            .map_err(|e| format!("Ошибка записи установщика: {e}"))?;
        downloaded += read as u64;
        if last_notify.elapsed() >= Duration::from_millis(80) {
            last_notify = Instant::now();
            on_progress(downloaded, total_bytes);
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Ошибка сохранения установщика: {e}"))?;
    drop(writer);
    on_progress(downloaded, total_bytes);

    if downloaded == 0 || magic_len < 2 || magic != [b'M', b'Z'] {
        let _ = fs::remove_file(&part_path);
        return Err("Скачанный файл повреждён или не является .exe установщиком".to_string());
    }

    if dest_path.exists() {
        let _ = fs::remove_file(&dest_path);
    }
    fs::rename(&part_path, &dest_path)
        .map_err(|e| format!("Не удалось сохранить установщик: {e}"))?;
    Ok(dest_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_semver_parsing_and_comparison() {
        assert_eq!(parse_semver("2.2.0"), Some((2, 2, 0, false)));
        assert_eq!(parse_semver("v2.3.1"), Some((2, 3, 1, false)));
        assert_eq!(parse_semver("v2.3.0-beta.1"), Some((2, 3, 0, true)));

        assert!(is_newer_version("2.2.0", "v2.2.1"));
        assert!(is_newer_version("2.2.0", "2.3.0"));
        assert!(is_newer_version("2.9.0", "v2.10.0"));
        assert!(is_newer_version("2.2.0-beta.1", "2.2.0"));
        assert!(!is_newer_version("2.2.0", "v2.2.0"));
        assert!(!is_newer_version("2.2.0", "2.1.9"));
        assert!(!is_newer_version("2.2.0", "2.2.0-rc.1"));
    }

    #[test]
    fn test_parse_github_release_json_picks_setup_exe() {
        let sample = r###"{
            "tag_name": "v2.3.0",
            "name": "ExplorerVision v2.3.0",
            "html_url": "https://github.com/Jent12312/ExplorerVision/releases/tag/v2.3.0",
            "body": "## What's New\r\n- Auto-updater support\r\n- Multi-monitor glass fixes",
            "assets": [
                {
                    "name": "ExplorerVision-portable.zip",
                    "size": 1024,
                    "browser_download_url": "https://github.com/Jent12312/ExplorerVision/releases/download/v2.3.0/ExplorerVision-portable.zip"
                },
                {
                    "name": "ExplorerVision_Setup_v2.3.0.exe",
                    "size": 17193042,
                    "browser_download_url": "https://github.com/Jent12312/ExplorerVision/releases/download/v2.3.0/ExplorerVision_Setup_v2.3.0.exe"
                }
            ]
        }"###;

        let info = parse_github_release_json(sample).unwrap();
        assert_eq!(info.version, "2.3.0");
        assert_eq!(info.tag_name, "v2.3.0");
        assert_eq!(
            info.asset_name.as_deref(),
            Some("ExplorerVision_Setup_v2.3.0.exe")
        );
        assert_eq!(info.asset_size, Some(17193042));
        assert!(info
            .download_url
            .as_deref()
            .unwrap()
            .ends_with("ExplorerVision_Setup_v2.3.0.exe"));
        assert!(!info.notes.contains('•'));
        assert!(info.notes.contains("Auto-updater support"));
    }

    #[test]
    fn test_parse_https_url_validates_github_hosts() {
        let (host, port, path) = parse_https_url(
            "https://github.com/Jent12312/ExplorerVision/releases/download/v2.3.0/Setup.exe",
        )
        .unwrap();
        assert_eq!(host, "github.com");
        assert_eq!(port, 443);
        assert_eq!(
            path,
            "/Jent12312/ExplorerVision/releases/download/v2.3.0/Setup.exe"
        );

        assert!(parse_https_url("http://github.com/foo").is_err());
        assert!(parse_https_url("https://evil.example.com/Setup.exe").is_err());
    }
}
