// Standalone SenseVoice transcribe smoke test.
// Run: cargo run --example sensevoice_smoke -- <model_dir> [wav]
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, Wave,
};

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: sensevoice_smoke <model_dir> [wav]");
    let wav = std::env::args().nth(2).unwrap_or_else(|| {
        std::fs::read_dir(&dir)
            .ok()
            .and_then(|mut it| it.next())
            .and_then(|e| e.ok())
            .map(|e| e.path().to_string_lossy().to_string())
            .expect("no wav given")
    });

    let model = std::path::Path::new(&dir).join("model.int8.onnx");
    let tokens = std::path::Path::new(&dir).join("tokens.txt");

    let mut cfg = OfflineRecognizerConfig::default();
    cfg.model_config.sense_voice = OfflineSenseVoiceModelConfig {
        model: Some(model.to_string_lossy().to_string()),
        language: Some("auto".to_string()),
        use_itn: true,
    };
    cfg.model_config.tokens = Some(tokens.to_string_lossy().to_string());
    cfg.model_config.provider = Some("cpu".to_string());
    cfg.model_config.num_threads = 2;

    let recognizer = OfflineRecognizer::create(&cfg).expect("create recognizer");
    let wave = Wave::read(&wav).expect("read wav");
    let sr = wave.sample_rate();
    let samples = wave.samples();
    let dur = samples.len() as f64 / sr as f64;

    let stream = recognizer.create_stream();
    stream.accept_waveform(sr, samples);
    recognizer.decode(&stream);

    match stream.get_result() {
        Some(r) => println!("TEXT: {}\n(audio {:.2}s)", r.text, dur),
        None => eprintln!("no result"),
    }
}
