use super::{F, M, Page, State, action, choices, pick, rates, reset, row, toggle, unit};
fn host_options(state: &State) -> Vec<String> {
    let mut options = vec!["System default".to_owned()];
    for host in &state.audio_hosts {
        if !options.contains(&host.name) {
            options.push(host.name.clone());
        }
    }
    if let Some(current) = &state.draft.hardware.audio_host
        && !options.contains(current)
    {
        options.push(current.clone());
    }
    options
}

fn device_options(state: &State) -> Vec<String> {
    let mut options = vec!["System default".to_owned()];
    let selected_host = state.draft.hardware.audio_host.as_deref();
    for host in &state.audio_hosts {
        if selected_host.is_some_and(|selected| selected != host.name) {
            continue;
        }
        for device in &host.devices {
            if !options.contains(&device.name) {
                options.push(device.name.clone());
            }
        }
    }
    if let Some(current) = &state.draft.hardware.audio_device
        && !options.contains(current)
    {
        options.push(current.clone());
    }
    options
}

fn latency_label(state: &State) -> String {
    let hardware = &state.draft.hardware;
    match (hardware.audio_buffer_frames, hardware.audio_sample_rate) {
        (Some(frames), Some(rate)) => {
            format!(
                "Output buffer latency: {:.1} ms",
                f64::from(frames) * 1_000.0 / f64::from(rate)
            )
        }
        (Some(frames), None) => format!(
            "Output buffer: {frames} frames (latency ≈ {:.1} ms at 48 kHz)",
            f64::from(frames) * 1_000.0 / 48_000.0
        ),
        _ => "Output buffer: device default".to_owned(),
    }
}

pub(crate) fn view(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let h = &a.draft.hardware;
    p.group("Output Device");
    let host: fn(Option<String>) -> M = M::SetAudioHost;
    for (name, desc, options, current, set) in [
        (
            "Audio host",
            "Choose the audio system.",
            host_options(a),
            &h.audio_host,
            host,
        ),
        (
            "Output device",
            "Send playback to these speakers or headphones.",
            device_options(a),
            &h.audio_device,
            M::SetAudioDevice,
        ),
    ] {
        p.row(
            name,
            desc,
            "speakers",
            current.is_some().then(|| set(None)),
            pick(
                t,
                options,
                current.clone().unwrap_or_else(|| "System default".into()),
                move |v| set((v != "System default").then_some(v)),
                240.,
            ),
        );
    }
    p.field(
        "Sample rate",
        "Use the device rate or choose a fixed frequency.",
        "hz",
        F::AudioSampleRate,
        rates(a, t, F::AudioSampleRate),
    );
    p.field(
        "Buffer size",
        &latency_label(a),
        "latency",
        F::AudioBufferFrames,
        choices(
            t,
            vec![
                ("Default", ""),
                ("128 frames", "128"),
                ("256 frames", "256"),
                ("512 frames", "512"),
                ("1024 frames", "1024"),
                ("2048 frames", "2048"),
            ],
            a.text(F::AudioBufferFrames),
            |v| M::TextChanged(F::AudioBufferFrames, v.into()),
        ),
    );
    p.row(
        "Device check",
        "Apply output settings and check playback.",
        "test tone",
        None,
        row![
            action(t, "Apply", Some(M::ApplyAudio), true),
            action(
                t,
                if a.test_tone_active {
                    "Stop Test Tone"
                } else {
                    "Play Test Tone"
                },
                Some(M::ToggleTestTone),
                false
            )
        ]
        .into(),
    );
    p.group("Behavior");
    p.field(
        "Default clip micro-fade",
        "Smooth clip edges with a 5–20 ms fade. Set to zero to turn it off.",
        "clicks",
        F::AudioMicroFade,
        unit(a, t, F::AudioMicroFade, "ms"),
    );
    p.row(
        "Auto-reconnect device",
        "Resume playback when the output device returns.",
        "",
        reset(
            h.audio_reconnect,
            p.defaults.hardware.audio_reconnect,
            M::SetAudioReconnect,
        ),
        toggle(t, h.audio_reconnect, M::SetAudioReconnect),
    );
}
