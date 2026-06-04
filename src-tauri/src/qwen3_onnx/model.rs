use std::path::PathBuf;
use tauri::Emitter;

const GH_RELEASE_BASE: &str = "https://github.com/qingzhi0508/VoiceMind/releases/download/models";

const REQUIRED_FILES: &[&str] = &[
    "encoder_conv.onnx",
    "encoder_conv.onnx.data",
    "encoder_transformer.onnx",
    "encoder_transformer.onnx.data",
    "decoder_init.int8.onnx",
    "decoder_step.int8.onnx",
    "embed_tokens.bin",
    "tokenizer.json",
];

#[derive(Clone, serde::Serialize)]
pub struct Qwen3OnnxDownloadProgress {
    pub model_size: String,
    pub status: String,
    pub progress: f64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub current_file: String,
}

/// Get the base models directory (same as qwen_asr module).
fn get_models_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("com.voicemind.voiceinput").join("models"))
        .unwrap_or_else(|_| PathBuf::from("./models"))
}

/// Get the ONNX model directory for a given size.
pub fn get_onnx_model_dir(size: &str) -> PathBuf {
    get_models_dir().join(format!("qwen3-asr-onnx-{}", size))
}

/// Check if all required ONNX model files exist.
pub fn is_onnx_model_downloaded(size: &str) -> bool {
    let dir = get_onnx_model_dir(size);
        REQUIRED_FILES.iter().all(|f| dir.join(f).exists())
}

/// Download ONNX model as a zip from GitHub release, then extract.
pub async fn download_onnx_model(
    size: &str,
    app_handle: &tauri::AppHandle,
) -> Result<(), String> {
    if size != "0.6b" {
        return Err("Only 0.6b model size is supported for ONNX engine currently".into());
    }

    let model_dir = get_onnx_model_dir(size);
    std::fs::create_dir_all(&model_dir)
        .map_err(|e| format!("Failed to create model directory: {}", e))?;

    let zip_filename = format!("qwen3-asr-onnx-{}.zip", size);
    let url = format!("{}/{}", GH_RELEASE_BASE, zip_filename);

    let _ = app_handle.emit(
        "qwen3-onnx-download-progress",
        Qwen3OnnxDownloadProgress {
            model_size: size.to_string(),
            status: "downloading".to_string(),
            progress: 0.0,
            downloaded_bytes: 0,
            total_bytes: 0,
            current_file: zip_filename.clone(),
        },
    );

    let client = reqwest::Client::new();
    let resp = client
        .head(&url)
        .send()
        .await
        .map_err(|e| format!("HEAD request failed: {}", e))?;
    let total_size = resp.content_length().unwrap_or(0);

    let mut response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {}", e))?;

    let zip_path = model_dir.join(&zip_filename);
    let mut file = std::fs::File::create(&zip_path)
        .map_err(|e| format!("Failed to create zip file: {}", e))?;

    let mut downloaded: u64 = 0;
    use std::io::Write;

    while let Some(chunk) = response.chunk().await.map_err(|e| format!("Download stream error: {}", e))? {
        file.write_all(&chunk)
            .map_err(|e| format!("Write error: {}", e))?;
        downloaded += chunk.len() as u64;

        let progress = if total_size > 0 {
            (downloaded as f64 / total_size as f64) * 100.0
        } else {
            0.0
        };

        let _ = app_handle.emit(
            "qwen3-onnx-download-progress",
            Qwen3OnnxDownloadProgress {
                model_size: size.to_string(),
                status: "downloading".to_string(),
                progress,
                downloaded_bytes: downloaded,
                total_bytes: total_size,
                current_file: zip_filename.clone(),
            },
        );
    }
    drop(file);

    // Extract zip
    let _ = app_handle.emit(
        "qwen3-onnx-download-progress",
        Qwen3OnnxDownloadProgress {
            model_size: size.to_string(),
            status: "extracting".to_string(),
            progress: 100.0,
            downloaded_bytes: downloaded,
            total_bytes: total_size,
            current_file: "Extracting...".to_string(),
        },
    );

    extract_zip(&zip_path, &model_dir)?;

    // Clean up zip
    let _ = std::fs::remove_file(&zip_path);

    let _ = app_handle.emit(
        "qwen3-onnx-download-progress",
        Qwen3OnnxDownloadProgress {
            model_size: size.to_string(),
            status: "completed".to_string(),
            progress: 100.0,
            downloaded_bytes: 0,
            total_bytes: 0,
            current_file: "".to_string(),
        },
    );

    Ok(())
}

fn extract_zip(zip_path: &PathBuf, dest_dir: &PathBuf) -> Result<(), String> {
    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("Failed to open zip: {}", e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Failed to read zip: {}", e))?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)
            .map_err(|e| format!("Failed to read zip entry {}: {}", i, e))?;

        let entry_name = entry.name().to_string();
        // Skip directories
        if entry.is_dir() {
            continue;
        }
        // Flatten: extract only the file name, ignoring subdirectory structure
        let file_name = std::path::Path::new(&entry_name)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let dest_path = dest_dir.join(&file_name);
        let mut out = std::fs::File::create(&dest_path)
            .map_err(|e| format!("Failed to create {}: {}", file_name, e))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("Failed to extract {}: {}", file_name, e))?;
    }

    Ok(())
}

/// Delete ONNX model files for a given size.
pub fn delete_onnx_model(size: &str) -> Result<(), String> {
    let dir = get_onnx_model_dir(size);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to delete model directory: {}", e))?;
    }
    Ok(())
}
