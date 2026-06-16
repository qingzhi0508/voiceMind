use std::path::PathBuf;
use tauri::Emitter;

const REQUIRED_FILES: &[&str] = &["model.int8.onnx", "tokens.txt"];

const GH_RELEASE_BASE: &str = "https://github.com/qingzhi0508/VoiceMind/releases/download/models";
const ZIP_FILENAME: &str = "sensevoice-small.zip";

/// SenseVoice model directory: <models_dir>/sensevoice-small
pub fn get_model_dir() -> PathBuf {
    crate::settings::models_dir().join("sensevoice-small")
}

/// True if both required files are present.
pub fn is_model_downloaded() -> bool {
    let dir = get_model_dir();
    REQUIRED_FILES.iter().all(|f| dir.join(f).exists())
}

/// Delete the model directory if present.
pub fn delete_model() -> Result<(), String> {
    let dir = get_model_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("Failed to delete model dir: {}", e))?;
    }
    Ok(())
}

#[derive(Clone, serde::Serialize)]
pub struct DownloadProgress {
    pub status: String,        // "downloading" | "extracting" | "completed" | "failed"
    pub progress: f64,         // 0.0 .. 100.0
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub current_file: String,
}

/// Download + extract the SenseVoice model zip from the VoiceMind GitHub release.
pub async fn download_model(app_handle: &tauri::AppHandle) -> Result<(), String> {
    let model_dir = get_model_dir();
    std::fs::create_dir_all(&model_dir).map_err(|e| format!("Failed to create model dir: {}", e))?;

    let url = format!("{}/{}", GH_RELEASE_BASE, ZIP_FILENAME);
    let emit = |p: DownloadProgress| {
        let _ = app_handle.emit("sensevoice-download-progress", p);
    };

    emit(DownloadProgress {
        status: "downloading".into(),
        progress: 0.0,
        downloaded_bytes: 0,
        total_bytes: 0,
        current_file: ZIP_FILENAME.into(),
    });

    let client = reqwest::Client::new();
    let total_size = client
        .head(&url)
        .send()
        .await
        .map_err(|e| format!("HEAD failed: {}", e))?
        .content_length()
        .unwrap_or(0);
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {}", e))?;

    let zip_path = model_dir.join(ZIP_FILENAME);
    let mut file =
        std::fs::File::create(&zip_path).map_err(|e| format!("Create zip failed: {}", e))?;
    use std::io::Write;
    let mut downloaded: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Stream error: {}", e))?
    {
        file.write_all(&chunk).map_err(|e| format!("Write error: {}", e))?;
        downloaded += chunk.len() as u64;
        let progress = if total_size > 0 {
            downloaded as f64 / total_size as f64 * 100.0
        } else {
            0.0
        };
        emit(DownloadProgress {
            status: "downloading".into(),
            progress,
            downloaded_bytes: downloaded,
            total_bytes: total_size,
            current_file: ZIP_FILENAME.into(),
        });
    }
    drop(file);

    emit(DownloadProgress {
        status: "extracting".into(),
        progress: 100.0,
        downloaded_bytes: downloaded,
        total_bytes: total_size,
        current_file: "Extracting...".into(),
    });
    extract_zip(&zip_path, &model_dir)?;
    let _ = std::fs::remove_file(&zip_path);

    emit(DownloadProgress {
        status: "completed".into(),
        progress: 100.0,
        downloaded_bytes: 0,
        total_bytes: 0,
        current_file: String::new(),
    });
    Ok(())
}

fn extract_zip(zip_path: &PathBuf, dest_dir: &PathBuf) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("Open zip failed: {}", e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Read zip failed: {}", e))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Read entry {}: {}", i, e))?;
        if entry.is_dir() {
            continue;
        }
        let name = std::path::Path::new(entry.name())
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mut out = std::fs::File::create(dest_dir.join(&name))
            .map_err(|e| format!("Create {}: {}", name, e))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("Extract {}: {}", name, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_dir_is_under_models_dir() {
        let d = get_model_dir();
        assert!(d.ends_with("sensevoice-small"));
    }
}
