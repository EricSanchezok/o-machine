// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "../../src/providers/download.rs"]
mod download;
use download::trusted_download;
use om_ext_speech::{
    env::{DaemonAction, parse_cli_action_from},
    wave,
};

fn build_capture(sample_count: usize, amplitude: i16) -> Vec<u8> {
    let mut bytes = vec![0_u8; wave::HEADER_BYTES + sample_count * 2];
    if sample_count > 0 {
        let sample = amplitude.to_le_bytes();
        bytes[wave::HEADER_BYTES..wave::HEADER_BYTES + 2].copy_from_slice(&sample);
    }
    bytes
}

#[test]
fn trusted_download_enforces_dashscope_allowlist_and_upgrades_to_https() {
    for accepted in [
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/2026/sample.wav?Expires=123",
        "https://dashscope-result-wlcb.oss-cn-wulanchabu.aliyuncs.com/2026/sample.wav?Expires=123",
        "https://dashscope-result-wlcb-acdr-1.oss-cn-wulanchabu-acdr-1.aliyuncs.com/2026/sample.wav?Expires=123",
        "https://dashscope-result-sh.oss-cn-shanghai.aliyuncs.com/2026/sample.wav",
    ] {
        let parsed = trusted_download(accepted);
        assert_eq!(
            parsed.map(|u| u.as_str().to_owned()).as_deref(),
            Some(accepted),
            "valid DashScope China OSS result URL should be accepted: {accepted}"
        );
    }

    let cleartext_url =
        "http://dashscope-result-wlcb.oss-cn-wulanchabu.aliyuncs.com/2026/sample.WAV?sig=abc";
    let upgraded = trusted_download(cleartext_url);
    assert_eq!(
        upgraded.map(|u| u.as_str().to_owned()).as_deref(),
        Some(
            "https://dashscope-result-wlcb.oss-cn-wulanchabu.aliyuncs.com/2026/sample.WAV?sig=abc"
        )
    );

    for rejected in [
        "",
        "not a url",
        "file:///etc/passwd.wav",
        "ftp://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://127.0.0.1/audio.wav",
        "https://[::1]/audio.wav",
        "https://169.254.169.254/latest/meta-data/audio.wav",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com.evil.example/audio.wav",
        "https://evil.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-bj.oss-cn-.aliyuncs.com/audio.wav",
        "https://dashscope-result--bj.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-bj-.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-bj.oss-cn-beijing-.aliyuncs.com/audio.wav",
        "https://sub.dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-sgp.oss-ap-southeast-1.aliyuncs.com/audio.wav",
        "https://evil.example/audio.wav",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com:8443/audio.wav",
        "http://dashscope-result-bj.oss-cn-beijing.aliyuncs.com:443/audio.wav",
        "http://dashscope-result-bj.oss-cn-beijing.aliyuncs.com:8080/audio.wav",
        "https://user@dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://user:pass@dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav#fragment",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.mp3",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/audio.wav.txt",
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/",
    ] {
        assert!(
            trusted_download(rejected).is_none(),
            "expected SSRF / invalid download URL to be rejected: {rejected}"
        );
    }
}

#[test]
fn wave_capture_enforces_silence_and_min_max_duration_bounds() {
    // Minimum duration is 100 ms = 1600 samples (3200 PCM bytes).
    let mut too_short = build_capture(1599, 1024);
    assert_eq!(
        wave::finalize_capture(&mut too_short),
        Err(wave::InvalidWave)
    );

    let mut min_valid = build_capture(1600, 16);
    assert_eq!(wave::finalize_capture(&mut min_valid), Ok(()));
    assert_eq!(wave::check_capture(&min_valid), Ok(()));

    let mut min_negative_threshold = build_capture(1600, -16);
    assert_eq!(wave::finalize_capture(&mut min_negative_threshold), Ok(()));

    // Silent or sub-threshold buffers (|sample| < 16) are rejected.
    for quiet_amplitude in [0_i16, 1, -1, 15, -15] {
        let mut quiet = vec![0_u8; wave::HEADER_BYTES + 1600 * 2];
        for chunk in quiet[wave::HEADER_BYTES..].as_chunks_mut::<2>().0 {
            chunk.copy_from_slice(&quiet_amplitude.to_le_bytes());
        }
        assert_eq!(
            wave::finalize_capture(&mut quiet),
            Err(wave::InvalidWave),
            "amplitude {quiet_amplitude} should be treated as silence"
        );
    }

    // Maximum duration is 30 s (MAX_CAPTURE_BYTES).
    let max_samples = (wave::MAX_CAPTURE_BYTES - wave::HEADER_BYTES) / 2;
    let mut max_valid = build_capture(max_samples, 512);
    assert_eq!(max_valid.len(), wave::MAX_CAPTURE_BYTES);
    assert_eq!(wave::finalize_capture(&mut max_valid), Ok(()));
    assert_eq!(wave::check_capture(&max_valid), Ok(()));

    let mut too_long = build_capture(max_samples + 1, 512);
    assert_eq!(too_long.len(), wave::MAX_CAPTURE_BYTES + 2);
    assert_eq!(
        wave::finalize_capture(&mut too_long),
        Err(wave::InvalidWave)
    );

    // Odd PCM byte count and corrupted RIFF header are rejected.
    let mut odd_len = vec![0_u8; wave::HEADER_BYTES + 3201];
    odd_len[wave::HEADER_BYTES..wave::HEADER_BYTES + 2].copy_from_slice(&512_i16.to_le_bytes());
    assert_eq!(wave::finalize_capture(&mut odd_len), Err(wave::InvalidWave));

    let mut wrong_rate = min_valid.clone();
    wrong_rate[24..28].copy_from_slice(&wave::PLAYBACK_RATE.to_le_bytes());
    assert_eq!(wave::check_capture(&wrong_rate), Err(wave::InvalidWave));
}

#[test]
fn daemon_cli_action_handles_version_flags_and_rejects_unknown_args() {
    assert_eq!(
        parse_cli_action_from(["oms-ext-speech"]),
        Ok(DaemonAction::Run)
    );
    assert_eq!(
        parse_cli_action_from(["oms-ext-speech", "--version"]),
        Ok(DaemonAction::PrintVersion)
    );
    assert_eq!(
        parse_cli_action_from(["oms-ext-speech", "-V"]),
        Ok(DaemonAction::PrintVersion)
    );
    assert!(parse_cli_action_from(["oms-ext-speech", "--version", "extra"]).is_err());
    assert!(parse_cli_action_from(["oms-ext-speech", "--unknown"]).is_err());
}
