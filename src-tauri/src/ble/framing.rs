//! BLE audio frame parsing and control message reassembly.
//!
//! ## Audio frame format (each VM_AUDIO write)
//!   Byte 0-1: sequence number (u16 LE)
//!   Byte 2:    flags (bit7=AudioStart, bit6=AudioEnd, bit5=Opus)
//!   Byte 3-4: original sample rate (u16 LE)
//!   Byte 5:    channel count
//!   Byte 6-N:  Opus frame data or raw PCM payload. Start/end frames may have no payload.
//!
//! ## Control message (VM_CTRL write)
//!   Raw bytes of a JSON Envelope (same as TCP protocol).
//!   For messages exceeding BLE MTU, a simple chunking protocol is used:
//!     Byte 0: bit7=has-more-follows, bit6=format(0=control,1=audio), bit5-0=chunk-index
//!     Byte 1: total chunks (set on first chunk, 0 on subsequent)

/// Flags byte bit positions for BLE audio frames.
pub mod flags {
    pub const AUDIO_START: u8 = 0b1000_0000;
    pub const AUDIO_END: u8 = 0b0100_0000;
    pub const CODEC_OPUS: u8 = 0b0010_0000;
}

/// Parsed BLE audio frame.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub seq: u16,
    pub is_start: bool,
    pub is_end: bool,
    pub is_opus: bool,
    pub sample_rate: u16,
    pub channels: u8,
    pub payload: Vec<u8>,
}

/// Parse a raw VM_AUDIO write into an AudioFrame.
pub fn parse_audio_frame(data: &[u8]) -> Result<AudioFrame, String> {
    if data.len() < 6 {
        return Err(format!("Audio frame too short: {} bytes (need >= 6)", data.len()));
    }

    let seq = u16::from_le_bytes([data[0], data[1]]);
    let flag_byte = data[2];
    let sample_rate = u16::from_le_bytes([data[3], data[4]]);
    let channels = data[5];
    let payload = data[6..].to_vec();

    Ok(AudioFrame {
        seq,
        is_start: flag_byte & flags::AUDIO_START != 0,
        is_end: flag_byte & flags::AUDIO_END != 0,
        is_opus: flag_byte & flags::CODEC_OPUS != 0,
        sample_rate,
        channels,
        payload,
    })
}

/// Chunking header for control messages that exceed MTU.
#[derive(Debug, Clone)]
pub struct ChunkHeader {
    pub has_more: bool,
    pub is_audio: bool,
    pub chunk_index: u8,
    pub total_chunks: u8,
}

/// Parse a chunking header byte.
pub fn parse_chunk_header(byte0: u8, byte1: u8) -> ChunkHeader {
    ChunkHeader {
        has_more: byte0 & 0b1000_0000 != 0,
        is_audio: byte0 & 0b0100_0000 != 0,
        chunk_index: byte0 & 0b0001_1111,
        total_chunks: if byte1 > 0 { byte1 } else { 1 },
    }
}

/// Control message reassembler for BLE.
/// Collects chunks until a complete message is received.
pub struct ControlReassembler {
    buffer: Vec<u8>,
    expected_chunks: u8,
    received_chunks: u8,
}

impl ControlReassembler {
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            expected_chunks: 0,
            received_chunks: 0,
        }
    }

    /// Feed a chunk. Returns `Some(complete_data)` when all chunks received.
    pub fn feed(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < 2 {
            // Unchunked message — return directly
            return Some(data.to_vec());
        }

        let header = parse_chunk_header(data[0], data[1]);

        if header.chunk_index == 0 {
            // First chunk — reset state
            self.buffer.clear();
            self.expected_chunks = header.total_chunks;
            self.received_chunks = 0;
        }

        self.buffer.extend_from_slice(&data[2..]);
        self.received_chunks += 1;

        if !header.has_more && self.received_chunks >= self.expected_chunks {
            let result = self.buffer.clone();
            self.buffer.clear();
            self.expected_chunks = 0;
            self.received_chunks = 0;
            return Some(result);
        }

        None
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.expected_chunks = 0;
        self.received_chunks = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_audio_frame_basic() {
        let data = vec![
            0x01, 0x00, // seq = 1
            flags::AUDIO_START | flags::CODEC_OPUS, // flags
            0x80, 0x3E, // sample rate = 16000
            0x01,       // channels = 1
            0xAA, 0xBB, 0xCC, // opus payload
        ];
        let frame = parse_audio_frame(&data).unwrap();
        assert_eq!(frame.seq, 1);
        assert!(frame.is_start);
        assert!(!frame.is_end);
        assert!(frame.is_opus);
        assert_eq!(frame.sample_rate, 16000);
        assert_eq!(frame.channels, 1);
        assert_eq!(frame.payload, vec![0xAA, 0xBB, 0xCC]);
    }

    #[test]
    fn test_parse_audio_frame_too_short() {
        let data = vec![0x01, 0x00, 0x00];
        assert!(parse_audio_frame(&data).is_err());
    }

    #[test]
    fn test_control_reassembler_single_chunk() {
        let mut r = ControlReassembler::new();
        // Single chunk: byte0=0x00 (no more, chunk 0), byte1=1 (total=1), then data
        let result = r.feed(&vec![0x00, 0x01, 0x7B, 0x7D]); // {"}"}
        assert!(result.is_some());
        assert_eq!(result.unwrap(), vec![0x7B, 0x7D]);
    }

    #[test]
    fn test_control_reassembler_multi_chunk() {
        let mut r = ControlReassembler::new();
        // Chunk 0: has_more=true, chunk_index=0, total=2
        let r1 = r.feed(&vec![0b1000_0000, 0x02, 0x7B]); // {
        assert!(r1.is_none());
        // Chunk 1: has_more=false, chunk_index=1, total=0
        let r2 = r.feed(&vec![0b0000_0001, 0x00, 0x7D]); // }
        assert!(r2.is_some());
        assert_eq!(r2.unwrap(), vec![0x7B, 0x7D]);
    }

    #[test]
    fn test_control_reassembler_unchunked() {
        let mut r = ControlReassembler::new();
        // Less than 2 bytes — treated as unchunked
        let result = r.feed(&vec![0x7B]);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), vec![0x7B]);
    }
}
