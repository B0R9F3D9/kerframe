# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.1](https://github.com/B0R9F3D9/kerframe/compare/v0.1.0...v0.1.1) (2027-01-02)


### Bug Fixes

* align FFmpeg discovery, codec validation and macOS AV1 builds ([fbc4673](https://github.com/B0R9F3D9/kerframe/commit/fbc4673efabb0a2fb7ef843d2ab84db6b90112bb))
* align FFmpeg discovery, Windows checks and macOS AV1 builds ([594b760](https://github.com/B0R9F3D9/kerframe/commit/594b76067c1f5f4a489321218ab47e6d3beaac7d))
* **ci:** stop skipping release when main advances during CI ([c2cb799](https://github.com/B0R9F3D9/kerframe/commit/c2cb799c76e7da62fd97ee608805a549e8a60deb))
* **ci:** stop skipping release when main advances during CI ([2d9c73e](https://github.com/B0R9F3D9/kerframe/commit/2d9c73ea62b05d1dc949aeceb1696f8ee2936f44))
* **media:** guard platform-specific test imports and preserve worker minimum ([00ec2bf](https://github.com/B0R9F3D9/kerframe/commit/00ec2bfc83848f51c21721a06416d0301ce73340))


### Performance

* merge ordered project diffs and reuse timeline content bounds ([2140795](https://github.com/B0R9F3D9/kerframe/commit/21407950f673be2e321c759103676f078cf819f1))


### Refactoring

* own still export results in session and clarify UI imports ([0ea9eda](https://github.com/B0R9F3D9/kerframe/commit/0ea9eda6236f553e88806fc284aee07194a45b4d))
* remove repeated work and consolidate Kerframe domain logic ([bb48604](https://github.com/B0R9F3D9/kerframe/commit/bb486041d3bf72c257c996400fd48b5bab26b8da))

## 0.1.0 (2026-12-31)


### Features

* adopt GPL-3.0-or-later and enable x264 and x265 exports ([3295f22](https://github.com/B0R9F3D9/kerframe/commit/3295f220d14c644fb9bd56127b8d1e6171b0fe27))
* **audio:** add audio conform cache and streaming playback ([6655d8c](https://github.com/B0R9F3D9/kerframe/commit/6655d8cb71da7a71f488b9b5494b0ba3a5be86ea))
* **audio:** add clip varispeed resampling ([771cd05](https://github.com/B0R9F3D9/kerframe/commit/771cd05fd78729a8788e7cd5f8ea6eb074d120d6))
* **audio:** add DSP chain and two-pass loudness normalization ([42aeae8](https://github.com/B0R9F3D9/kerframe/commit/42aeae8aa5b06765954dd7f6103f08b013643959))
* **audio:** add live gain override, smoothing and preroll gate ([1551445](https://github.com/B0R9F3D9/kerframe/commit/155144575e82372992d68d299ce87a795e2a9164))
* **audio:** add micro-fades and audio crossfades ([91d6556](https://github.com/B0R9F3D9/kerframe/commit/91d65563b3695c63145acc8a99e3be50ba6a93c7))
* **audio:** implement cpal playback and master clock ([5192748](https://github.com/B0R9F3D9/kerframe/commit/5192748395963ba077f5d9cd0fac7c9f12c7ce32))
* **audio:** implement deterministic offline mixing ([d90f86a](https://github.com/B0R9F3D9/kerframe/commit/d90f86a092662661f9d0e26fcf9294357cddeb61))
* **audio:** publish live project snapshots and lock-free playback meters ([68c6889](https://github.com/B0R9F3D9/kerframe/commit/68c688952df3c62ede907169994cd93a5da74433))
* **autosave:** implement crash recovery and rolling autosaves (3.12) ([95d4af6](https://github.com/B0R9F3D9/kerframe/commit/95d4af69fecfc9286177de05e9baf3c3b29ede3d))
* **autosave:** recover unsaved edits after a crash and rotate backups ([0dd7570](https://github.com/B0R9F3D9/kerframe/commit/0dd7570572a10443296f997917f49668393f1cbc))
* **bench:** warmup real modes, stage percentiles, decoder path, project range and byte counters ([bcfa94f](https://github.com/B0R9F3D9/kerframe/commit/bcfa94fac6dd9258518775ab173c681bf91efbe2))
* **cli:** add ExportService with isolated GpuContext and cancellation ([e4b5d54](https://github.com/B0R9F3D9/kerframe/commit/e4b5d547725d88d6dfd77bbd21b90cbe39559a02))
* **cli:** add render, probe and encoders and close Phase 1 ([b5e6ce7](https://github.com/B0R9F3D9/kerframe/commit/b5e6ce7ea29d8df0848deefb4a9c891a3f22f1c2))
* **core:** add history entries and jump_to_history API ([f2cb37c](https://github.com/B0R9F3D9/kerframe/commit/f2cb37c2743376d82d396ea29470e8c033e30497))
* **core:** add InsertClip command with ripple scopes and link-group remapping ([06b1787](https://github.com/B0R9F3D9/kerframe/commit/06b1787f8061630002ad07b829d45356d53b3be7))
* **core:** add media bins and full AppSettings DTO ([9af8c6e](https://github.com/B0R9F3D9/kerframe/commit/9af8c6eb1e29d51b6014d915edfaf29e61aab6c8))
* **core:** extend undo coalescing for inspector audio, effects, and ducking ([e93d8ab](https://github.com/B0R9F3D9/kerframe/commit/e93d8ab4e357d948978405b7cd0fb2aa6ef1ced7))
* **core:** implement project model, transactions, engine and serialization ([1af6451](https://github.com/B0R9F3D9/kerframe/commit/1af6451994ad8e514c53559b32afaeda319aa983))
* **core:** sync schema extensions with validation fixes ([b54fb3a](https://github.com/B0R9F3D9/kerframe/commit/b54fb3ac5bea946dcf46b42456ca1c86723501a3))
* **diagnostics:** structured session logging, ffmpeg bridge and sanitized bundles ([3ab6321](https://github.com/B0R9F3D9/kerframe/commit/3ab63210a26860f2545c296fa672b0a07386d0e1))
* **editor:** add 3.4b project shell, hover menus and preroll scrub ([446e4eb](https://github.com/B0R9F3D9/kerframe/commit/446e4eb2e330c6f393342a8741420b8cbf4cd2d4))
* **editor:** add timeline navigation, frame-aligned Razor cuts and undo controls ([f12e76f](https://github.com/B0R9F3D9/kerframe/commit/f12e76f8d8a5c3ef7d93d375b5a49ae002921f4f))
* **editor:** add timeline waveforms, I-frame thumbnails and .tpack cache ([0ad1c6b](https://github.com/B0R9F3D9/kerframe/commit/0ad1c6b74f71a0e8e2c074828ad90c1bd533dde9))
* **editor:** add virtualized Explorer, Media Pool cards, Source Monitor and internal D&D ([f0198ed](https://github.com/B0R9F3D9/kerframe/commit/f0198ed593be847e71d0da08bd899291ffd45e67))
* **editor:** complete 3.5 ripple edits, linked A/V and J/L-cut ([907cf5f](https://github.com/B0R9F3D9/kerframe/commit/907cf5fb3e7147bfd487737e6cec9a575f536b6b))
* **editor:** complete 3.6 timeline markers and J/K/L shuttle ([985e14c](https://github.com/B0R9F3D9/kerframe/commit/985e14cf293845e45335330cc6c04ad8342e01fb))
* **editor:** complete 3.7 on-canvas gizmos and viewport controls ([d428cb9](https://github.com/B0R9F3D9/kerframe/commit/d428cb96f8610aa289125af2b7ae35a1a2b928be))
* **editor:** complete 3.8 OBS multitrack import layout ([84473f0](https://github.com/B0R9F3D9/kerframe/commit/84473f00efba96c5abe49dbf69e530f6812dce59))
* **editor:** complete timeline ergonomics 3.4 ([aadb13d](https://github.com/B0R9F3D9/kerframe/commit/aadb13d4a98ab6ccfa0449e1d0f8aa769cdc8dd4))
* **editor:** complete timeline ergonomics and visual polish ([91a47b8](https://github.com/B0R9F3D9/kerframe/commit/91a47b8b47f5b54be8d7f8811e8fc09891e77e87))
* **editor:** connect Live MCP to the editor control loop and settings (5.1) ([95ffb7c](https://github.com/B0R9F3D9/kerframe/commit/95ffb7c57b5f4fed10fb7aafe178fe4b68ac6903))
* **editor:** integrate timeline editing, scroll-aware controls and resolved theme tokens ([be7a55e](https://github.com/B0R9F3D9/kerframe/commit/be7a55e5d2dbd9fe9de6b97aa2199cda81ae7046))
* **editor:** move clips with collision-aware snapping and transient GPU preview ([ef86d79](https://github.com/B0R9F3D9/kerframe/commit/ef86d793962c600e42e0cbbd474faadd492f9c16))
* **editor:** polish Explorer/Media Pool views, high-res tooltips and Source monitor ([34e6a02](https://github.com/B0R9F3D9/kerframe/commit/34e6a021269540ec9b62102ff2441a4d8e99406a))
* **editor:** share UI/preview GpuContext, add 4-slot sRGB ring and DeviceLost recovery ([69220f9](https://github.com/B0R9F3D9/kerframe/commit/69220f9e1755d70c80f80bd1d3ccdc2f971640c9))
* **editor:** synchronize project playback, GPU preview and timeline scrubbing ([01e4f21](https://github.com/B0R9F3D9/kerframe/commit/01e4f21e0c65bbb31773ab6cf1ee89f0a5234821))
* **export-ui:** rebuild export modal in Settings style ([8d59650](https://github.com/B0R9F3D9/kerframe/commit/8d59650afa69177643ffc358fb93f7d6dd3a9dd5))
* **export:** probe encoder profiles and harden native encoding ([0ec7ffb](https://github.com/B0R9F3D9/kerframe/commit/0ec7ffb0f7000b69751285f500c2bb04a1c0ed46))
* **export:** validate output settings and honor native stream configuration ([bde8711](https://github.com/B0R9F3D9/kerframe/commit/bde871158c12d068a625d330bf044fc8d60d4caa))
* implement mini-step 1.5 contracts, shaders, diagnostics, and CI ([3f1c6bb](https://github.com/B0R9F3D9/kerframe/commit/3f1c6bb34f9b4fe233a63a3c9e765d739d2205a6))
* **mcp:** connect the Live MCP bridge to the editor (5.1) ([6623cda](https://github.com/B0R9F3D9/kerframe/commit/6623cda1ef7575c5fbd563a7d343c2525ec14a69))
* **mcp:** serve local IPC and authenticated loopback HTTP through McpHost ([03ba1a6](https://github.com/B0R9F3D9/kerframe/commit/03ba1a6abb6a3c11d4926852190cbbda1ca14b5a))
* **media,render:** execute ExportConfig 3.7.1 fields in MediaEncoder and export pipeline ([89f51d9](https://github.com/B0R9F3D9/kerframe/commit/89f51d98af0021658ff8ace916e959947cd8b2d3))
* **media:** add cancellable sharded probe summary cache and expose thumbnail batch helper ([f98b3f3](https://github.com/B0R9F3D9/kerframe/commit/f98b3f3457edf875b39ac48b07a3086bd9f3b433))
* **media:** add native MediaEncoder export and audio muxing ([cc55a5e](https://github.com/B0R9F3D9/kerframe/commit/cc55a5e92ec896f698a44aa80f0abffbc29d2169))
* **media:** add native probes and isolated codec detection ([1bfe092](https://github.com/B0R9F3D9/kerframe/commit/1bfe0922eb5f08e23a63e27d1ce31ec80ab0b9a2))
* **media:** add paced thumbnail decoding, preview_rgba and swscale YUVJ normalization ([d79960e](https://github.com/B0R9F3D9/kerframe/commit/d79960efe8d6032205c12eb2c2687b0896df0911))
* **media:** add VFR PTS index and lazy packet-header indexing ([4fcfdf5](https://github.com/B0R9F3D9/kerframe/commit/4fcfdf5e30a561183a1777f35532d855d1cd5e9e))
* **media:** complete 3.9 async decode scheduler ([5dfc395](https://github.com/B0R9F3D9/kerframe/commit/5dfc395487f881f3be8d197c763bbe3b8493b869))
* **media:** decode sample-accurate planar PCM ([15bcedd](https://github.com/B0R9F3D9/kerframe/commit/15bcedd5d0f8a66ba3f76355f6a4899bdea980cb))
* **media:** define DecodedFrame and FrameProvider contract ([44300e3](https://github.com/B0R9F3D9/kerframe/commit/44300e3f6d368cc09f9d2f4a179e7719edeb7704))
* **media:** implement ffprobe, rsmpeg decoder, cache, peaks and encoder probe ([b3b2f4f](https://github.com/B0R9F3D9/kerframe/commit/b3b2f4feb1b9c3892d7f8e34179028f296d0b375))
* **render:** add GPU compositor, shader pipeline and color-correct export ([94dba49](https://github.com/B0R9F3D9/kerframe/commit/94dba49763b3036a5625ac25ecc170bf02b42109))
* **render:** add preroll preview updates and refine still export ([c96a3ad](https://github.com/B0R9F3D9/kerframe/commit/c96a3adb30bdaec5170885dfcb7a30759cccd2ac))
* **render:** export full-resolution still frames as PNG/JPEG ([5f70f02](https://github.com/B0R9F3D9/kerframe/commit/5f70f025fbd548dc701208b66e2fdd2bee008e88))
* **telemetry:** add live preview HUD, telemetry drawer and background jobs (3.10d) ([bd02426](https://github.com/B0R9F3D9/kerframe/commit/bd02426474bd78a860cda2ecfe2dfbb3020f31e9))
* **ui:** add 5-tab inspector and native GPU ColorPicker ([e290ab8](https://github.com/B0R9F3D9/kerframe/commit/e290ab823c934cb9d90b237ead62be6c70f21444))
* **ui:** add 5-tab inspector with ScrubField, wheel controls, and live preview ([47760ea](https://github.com/B0R9F3D9/kerframe/commit/47760ea4b9d2dfbc1401d961f9da84cff3d38d04))
* **ui:** add actionable toasts with configurable placement and SDF countdown ([368ad86](https://github.com/B0R9F3D9/kerframe/commit/368ad86b8098fe1966e5370752226a7c062ee204))
* **ui:** add native GPU ColorPicker widget and wire inspector color fields ([f02707b](https://github.com/B0R9F3D9/kerframe/commit/f02707b8914408c882ba57c6a516b27629d2ca7c))
* **ui:** add progressive-disclosure Export Modal, presets, and wire ExportService ([2a10e3d](https://github.com/B0R9F3D9/kerframe/commit/2a10e3d076a9ba13cd07829aca5cc3e2995d89fa))
* **ui:** add searchable Command Palette with keymap editing ([22aed06](https://github.com/B0R9F3D9/kerframe/commit/22aed068bf32814a21e98ccc482eacb44c9c6029))
* **ui:** add searchable command palette with keymap editing and session history ([c6397ed](https://github.com/B0R9F3D9/kerframe/commit/c6397ed4980a8c0fd322520bb71d78466cd6cd80))
* **ui:** close 3.1 and add preview/timeline primitives ([f715128](https://github.com/B0R9F3D9/kerframe/commit/f715128f38b155ef516350917e112d3b8f399107))
* **ui:** close 3.4c with history badges, preview fallbacks and cascade test ([29204cc](https://github.com/B0R9F3D9/kerframe/commit/29204ccfc8c9a4ca9eed4c5a216c1def63da1752))
* **ui:** drive timeline drag and scrub previews without app messages ([b804052](https://github.com/B0R9F3D9/kerframe/commit/b804052632c8c98f8e6556d62d954b90a4b809eb))
* **ui:** implement 3.10a settings window ([9cf5095](https://github.com/B0R9F3D9/kerframe/commit/9cf5095b65f2f608d0ddfdab49a3a36a310341b8))
* **ui:** isolate browser filmstrip GPU atlas and add viewport/exact-seek preview controls ([6bc5a4f](https://github.com/B0R9F3D9/kerframe/commit/6bc5a4f431de480b155c18b10f6f83c56297d5bb))
* **ui:** persist UiLayout v1 in ui_layout.json ([f6b4aab](https://github.com/B0R9F3D9/kerframe/commit/f6b4aabf2facb39e8e66048b98543a0881e32137))
* **ui:** preserve Source aspect ratio and versioned SlotBuffers rewrites ([134d566](https://github.com/B0R9F3D9/kerframe/commit/134d566078d9c6ef4697f20d3d290d0db3dd74ee))
* **ui:** redesign Settings modal (Zed-style layout, search, steppers, wheel selectors) ([a0e4097](https://github.com/B0R9F3D9/kerframe/commit/a0e409761db745ac551a5a92411be5ac359dcb9c))
* **ui:** redesign settings modal with Zed layout, search, and steppers ([8e5895f](https://github.com/B0R9F3D9/kerframe/commit/8e5895fa3b0ea01cb1dfe54ffe4fa47df25cef35))
* **vendor/iced_wgpu:** add adapter policy, DeviceFactory and post-present hooks ([9f751a7](https://github.com/B0R9F3D9/kerframe/commit/9f751a74ad98cc234fa05d6dcdf88176d1bb3690))


### Bug Fixes

* **autosave:** preserve history edits and queue order across recovery checkpoints ([70640c4](https://github.com/B0R9F3D9/kerframe/commit/70640c4004139de9f370143bd9a0a1d372ecbcc4))
* **bench:** clarify gpu timing n/a text and preserve specific fallback reason ([5109fc8](https://github.com/B0R9F3D9/kerframe/commit/5109fc80c4ce93042979a0c59c1939eec78d10dd))
* **bench:** isolate warmup, align export formats and time GPU passes and host copies ([93dc9e1](https://github.com/B0R9F3D9/kerframe/commit/93dc9e1ca9343138a8958c27daa02507bbe976b4))
* **bench:** measure encode throughput and pipelined transfer stats ([72f0779](https://github.com/B0R9F3D9/kerframe/commit/72f0779798d55a0e2b1ca34c24a305fb7e17f5cc))
* **bench:** remove encode sampling race and harden diagnostics ([5f466f6](https://github.com/B0R9F3D9/kerframe/commit/5f466f698345983760faa959553e3853964d204c))
* **bench:** use hardware encoders and add pipelined input mode ([d83ff11](https://github.com/B0R9F3D9/kerframe/commit/d83ff11f06c3b13859e9549fc98c4cbe233e99d6))
* **build:** align bindgen_upstream workspace dependency ([7d095b8](https://github.com/B0R9F3D9/kerframe/commit/7d095b84f0babd1e2ddff799be6fc7ea31ededdf))
* **build:** select Homebrew ffmpeg@8 for plain cargo ([f9f2a3f](https://github.com/B0R9F3D9/kerframe/commit/f9f2a3f617407dd4febe19adc283ca1215205f76))
* **build:** support FFmpeg 8 setup on Linux ([fe00d00](https://github.com/B0R9F3D9/kerframe/commit/fe00d004eef317143c15815a96fe42b4ab93b517))
* **build:** use bindgen 0.73.2 for FFmpeg 8 and preserve Linux link paths ([3199508](https://github.com/B0R9F3D9/kerframe/commit/3199508fe339978e5b80228ee14b28bc34d19972))
* **ci:** fix MSVC hwaccel cast, Linux VAAPI dlopen guard, and OpenH264 tolerance ([592b4f3](https://github.com/B0R9F3D9/kerframe/commit/592b4f309cf250fe248183b4a18e5c9e4db1a2ae))
* **ci:** preserve UTF-8 boundaries in the UI dependency check on Apple awk ([657c7f5](https://github.com/B0R9F3D9/kerframe/commit/657c7f5fba69729e43b808db99d682c8baf4cec6))
* **cli:** scope sysctl lint expectation to macOS ([b812dfe](https://github.com/B0R9F3D9/kerframe/commit/b812dfe87f9659e20bdc2001e249c817a033c546))
* **core:** harden ripple delete gap scopes and menu selection ([2b1e645](https://github.com/B0R9F3D9/kerframe/commit/2b1e645b9d2182ec98ba697f0d5aeaf5727ab783))
* **core:** harden track compatibility, link groups and audio diff ([5692536](https://github.com/B0R9F3D9/kerframe/commit/56925368522b9ec946af60ecbbbddaf8dbf07654))
* **core:** keep audio fade clamp noops in series and type merge keys ([5d8e19b](https://github.com/B0R9F3D9/kerframe/commit/5d8e19b868c789ffc1750f33fee1d50813c0c1fa))
* **core:** make history current-index jump a no-op ([c9dcb77](https://github.com/B0R9F3D9/kerframe/commit/c9dcb77cb5fc272c136bf1475c47631be75e16e7))
* **core:** make HistoryJumped.from_index optional ([3f95881](https://github.com/B0R9F3D9/kerframe/commit/3f958817ec0c417d9d822dcceff62ccbbbad3660))
* **core:** resolve sequence patterns per FFmpeg rules and clamp trim keyframes ([6e93c67](https://github.com/B0R9F3D9/kerframe/commit/6e93c67dadbcd29edcf644301c1cb610b2b3358f))
* **design:** address UI review interaction, GPU instancing and perf issues ([5ca4715](https://github.com/B0R9F3D9/kerframe/commit/5ca4715e397e89c47a04873112ebc23fc8945ce6))
* **design:** interaction bugs, GPU instancing and view() performance ([715060a](https://github.com/B0R9F3D9/kerframe/commit/715060a733ab115aeb548da9d0b650a3ed948581))
* **editor:** align fade handles attribute paste and transient previews ([e11fe17](https://github.com/B0R9F3D9/kerframe/commit/e11fe1736a9c76cabee9eaf0b261dd1cc7c2db4d))
* **editor:** harden group moves locks and grouped transient preview ([d9389f9](https://github.com/B0R9F3D9/kerframe/commit/d9389f948f2478a6a4978a6b9707ddcd7efea376))
* **editor:** isolate gesture undo series and defer group move repairs ([4dcb9eb](https://github.com/B0R9F3D9/kerframe/commit/4dcb9eb1a0c5bd0b8388f0cfbdbb6a9db79ac8bb))
* **export:** align modal controls, codec probes and native encoder formats ([3fb152a](https://github.com/B0R9F3D9/kerframe/commit/3fb152aafe08bb2cf9965fc1a0c4211f604cf6ed))
* **export:** isolate PCM shutdown from job cancellation during finalization ([d07dc8f](https://github.com/B0R9F3D9/kerframe/commit/d07dc8f68c58fdd1a86779412a49e74fc1696a04))
* harden clock publication, journal replay, and shared GPU validation ([fbf4413](https://github.com/B0R9F3D9/kerframe/commit/fbf44139f68ceb4260d765858991c6ce0b407ffe))
* **macos:** widen disk space arithmetic and align shortcuts and recovery tests ([92c3904](https://github.com/B0R9F3D9/kerframe/commit/92c3904aa399a611b9ffa89decd06f6804399bb0))
* **media:** borrow AVChannelLayout in resampler and retry ETXTBSY spawns ([5ea0b96](https://github.com/B0R9F3D9/kerframe/commit/5ea0b961b3bb3dfb098111fc1308280a54de76a7))
* **media:** invalidate cached codec probes after probe fix ([c1b3c2d](https://github.com/B0R9F3D9/kerframe/commit/c1b3c2d6e4cb25f2a355d30483926811ba941772))
* **media:** release Vulkan probe packet before codec context ([215e4c8](https://github.com/B0R9F3D9/kerframe/commit/215e4c89135351b9038350bedc5069c19ecdc74e))
* **media:** reserve front moov and validate FFmpeg options ([6f6c608](https://github.com/B0R9F3D9/kerframe/commit/6f6c60814f588adb75d57fc9b670acd86533a357))
* prevent DX12 resets on export and restore encoders and media after recovery ([cadbce6](https://github.com/B0R9F3D9/kerframe/commit/cadbce67c51d943bec3ec85efae77041418fb0bb))
* prevent SVT-AV1 reference semaphore traps on macOS export teardown ([e087786](https://github.com/B0R9F3D9/kerframe/commit/e0877862b81e3ba340e988db94fe093399bc055c))
* prevent SVT-AV1 semaphore traps during macOS export teardown ([b2c5ae4](https://github.com/B0R9F3D9/kerframe/commit/b2c5ae4e4f3a318513cbf8e4ee1acd3ad8f0e32a))
* **recovery:** preserve sessions across GPU restarts and replay the freshest valid edits ([bd29166](https://github.com/B0R9F3D9/kerframe/commit/bd29166ff78f826a56b7775802029d0e6edffc18))
* **render:** require native GPU identity and validate all lazy pipelines ([5284358](https://github.com/B0R9F3D9/kerframe/commit/5284358861d01c82960f79429b3ebdba00a18a40))
* tighten audio clock authority, replay isolation, and shared GPU validation ([401c26a](https://github.com/B0R9F3D9/kerframe/commit/401c26ae52f0cf1e23f11a90f75e55da6d040464))
* **ui:** adapt pasted attributes to target type duration and streams ([4ec06e8](https://github.com/B0R9F3D9/kerframe/commit/4ec06e88f7b20f241b46033772398773cd6a020c))
* **ui:** address command palette review findings ([7c718ac](https://github.com/B0R9F3D9/kerframe/commit/7c718ace051f46e2c999a57e8f86fa9d634f035e))
* **ui:** coalesce timeline input and preserve drag, resize and media cache state ([602d361](https://github.com/B0R9F3D9/kerframe/commit/602d361103e3e1ad5c5989b1a591b142da001721))
* **ui:** correct preview initialization timing and compile mount helpers only on Linux ([c1d4eae](https://github.com/B0R9F3D9/kerframe/commit/c1d4eaecf492147188cc727076106a1c9efc8d07))
* **ui:** guard filmstrip sRGB encode against zero ([4b79d3a](https://github.com/B0R9F3D9/kerframe/commit/4b79d3ae8652fc9f019a9ba996edadd8fbb63475))
* **ui:** guard macOS termination and configure Metal sRGB before presentation ([71aa995](https://github.com/B0R9F3D9/kerframe/commit/71aa9959f02d579f5ec14b1bc077d723a9b2da8e))
* **ui:** guard peaks sRGB decode against out-of-range input ([fbc6cfd](https://github.com/B0R9F3D9/kerframe/commit/fbc6cfd35b479e9744144bea227493e06093d276))
* **ui:** harden track height resize geometry and compact headers ([fa4a056](https://github.com/B0R9F3D9/kerframe/commit/fa4a05656ff247ab4e37603ee9528e9d6e6429dd))
* **ui:** isolate card scrollbars, keep Explorer menu full-size and draw timeline cues over media ([36dcdf9](https://github.com/B0R9F3D9/kerframe/commit/36dcdf9c686245c37dacfa74b56f40a7e00ca0fb))
* **ui:** isolate native GPU backends and route macOS Quit through window close ([a99069a](https://github.com/B0R9F3D9/kerframe/commit/a99069afcbfb8b21e9d7d5747d4ca22a4316dad7))
* **ui:** keep playback clock active when closing settings ([58350d0](https://github.com/B0R9F3D9/kerframe/commit/58350d064d9c56e17cbf9dd4a08c864a97e94172))
* **ui:** let editor children determine the cursor and cover design regressions ([8588654](https://github.com/B0R9F3D9/kerframe/commit/85886540c35e63a0a52e9544e36dcfbfee01a706))
* **ui:** preserve panel sizes and keep editor controls usable in small windows ([33bbff2](https://github.com/B0R9F3D9/kerframe/commit/33bbff2b31416ea76f5b63d4bb7cd9f7429ecf9b))
* **ui:** probe layout schema version and harden persistence contract ([7f41b22](https://github.com/B0R9F3D9/kerframe/commit/7f41b22e8d251f416a4e2628239b6321ea9e8856))
* **ui:** refine fade handles previews and curve envelopes ([1360963](https://github.com/B0R9F3D9/kerframe/commit/1360963b011e08318f23e4dda723463d3206bbc5))
* **ui:** stabilize toast layout, hover and action feedback ([8b926eb](https://github.com/B0R9F3D9/kerframe/commit/8b926eb8b5888f5b368087b983c47060c4f4fc40))
* wave 1 runtime correctness (clock, journal replay, shared GPU validation) ([4c04de9](https://github.com/B0R9F3D9/kerframe/commit/4c04de9968d0e174e4f77c84e540d643d595687a))


### Performance

* defer GPU pipeline creation and system font discovery until needed ([f7f8f6e](https://github.com/B0R9F3D9/kerframe/commit/f7f8f6e023964c57ced753a5839e92368fb15352))
* **media,render:** share FrameCache, bound PacketRing L2 budget and batch preview decode ([956de4f](https://github.com/B0R9F3D9/kerframe/commit/956de4f26cb036a3ea5608055a1a93cd13b73a50))
* **render:** optimize output compute pass and cache output resources ([c522df0](https://github.com/B0R9F3D9/kerframe/commit/c522df0d8726ee267d80047c55a384bc1b67fb4e))
* **render:** release idle GPU pools after export and align RGBA8 references ([16622ea](https://github.com/B0R9F3D9/kerframe/commit/16622eaa8823b41c23d12c13ce4d25ec290a0aac))
* **ui:** reduce player overlay overdraw with oriented SDF quads ([216ff85](https://github.com/B0R9F3D9/kerframe/commit/216ff85fa8655d939d94bd54531338f1d523dcd0))


### Refactoring

* **audio:** break mixer/source cycle, encapsulate mixer/resampler/source state, split playback and offline tests, remove real-clock test waits ([51f7da7](https://github.com/B0R9F3D9/kerframe/commit/51f7da795ee33faad478d5986bd825388da77cc6))
* **cli:** split bench tests and remove real-clock waits from CLI tests ([0bae227](https://github.com/B0R9F3D9/kerframe/commit/0bae2277192f6a3fc47b1946a040d50aa73c8f58))
* **core:** break module cycles, split model, move trim logic and use elapsed undo clock ([06aa02d](https://github.com/B0R9F3D9/kerframe/commit/06aa02dda2c65ddf3bf6a6905ad8a4aa31d85468))
* **design:** extract standalone UI kit (phase 3) ([f41fded](https://github.com/B0R9F3D9/kerframe/commit/f41fded8d57b94bbb576ba2de6ba017a4dc85c39))
* **design:** extract standalone UI kit (phase 3) ([e1b6acb](https://github.com/B0R9F3D9/kerframe/commit/e1b6acba9ebf3aaff723cf57246aa90e3f2951f0))
* enforce strict clippy complexity limits ([06d187d](https://github.com/B0R9F3D9/kerframe/commit/06d187d5a33e1fe44f0fe5706124fd3de728aa40))
* enforce strict clippy complexity limits and split long functions ([ae089ce](https://github.com/B0R9F3D9/kerframe/commit/ae089ce49851ce9c279cd1ab50d9fe76250b2137))
* extract session export/preview and decouple render from FFmpeg ([412697f](https://github.com/B0R9F3D9/kerframe/commit/412697ff01a03468c54e955f2263042f9f8ecb7d))
* keep WGSL sources alongside their owning crates ([7f10a66](https://github.com/B0R9F3D9/kerframe/commit/7f10a6674989251cabc411e091dbb083ecd9fea7))
* **media:** reorganize crate into domain directories, break module cycles, split decoder/index/thumbnails, encapsulate leaked fields ([20b67c9](https://github.com/B0R9F3D9/kerframe/commit/20b67c949f3404a9bfd8719f595e0f128f158b90))
* move WGSL sources into their owning crates ([0dcb6ca](https://github.com/B0R9F3D9/kerframe/commit/0dcb6ca34d76f5cf87d1feaa5d48221bbbdb9edb))
* plan native export specs directly without legacy ffmpeg CLI args ([210ea86](https://github.com/B0R9F3D9/kerframe/commit/210ea86a850a64814a0e731bf7e01020015bbea5))
* remove legacy ffmpeg CLI export planning ([2a39e01](https://github.com/B0R9F3D9/kerframe/commit/2a39e0172afed40503c90b818dc87b5811560be5))
* **render:** split pipeline and compositor modules, break cycles, encapsulate GPU resources, split golden and preview tests, remove real-clock test waits ([15323d8](https://github.com/B0R9F3D9/kerframe/commit/15323d870675191090e019e0de55f7a3cbf4e5aa))
* **session:** extract headless session services (phase 1) ([0b3db8f](https://github.com/B0R9F3D9/kerframe/commit/0b3db8f073aee077cb60899df4868766213c814c))
* **session:** extract headless session services (phase 1) ([299aac3](https://github.com/B0R9F3D9/kerframe/commit/299aac300ace22994ccff06382d795c46ba0c250))
* **session:** extract preview control, transport and timeline planning (phase 2B) ([9f80cb6](https://github.com/B0R9F3D9/kerframe/commit/9f80cb65cd998364e0a36ee4656ed3c35c2cd1d9))
* **session:** extract preview control, transport and timeline planning (phase 2B) ([0869a92](https://github.com/B0R9F3D9/kerframe/commit/0869a9257230c17c05b4cc5fad18d984ac7af695))
* **session:** extract project IO, import and MCP control (phase 2A) ([7c99f69](https://github.com/B0R9F3D9/kerframe/commit/7c99f69e69fcd747ab6b8d1bb7f56d8070a00629))
* **session:** extract project IO, import and MCP control (phase 2A) ([4af8c67](https://github.com/B0R9F3D9/kerframe/commit/4af8c67879773e7aad36caeabfabfc934f605d00))
* **tests:** organize editor, timeline, core and render cases by domain ([9bd34fa](https://github.com/B0R9F3D9/kerframe/commit/9bd34fa19598c45ef939ae8a5b9194c6b34e9d7d))
* **tests:** organize numbered suites by domain ([d3012da](https://github.com/B0R9F3D9/kerframe/commit/d3012dabb98f496ca553438dc1c10731e085681e))
* **ui:** break module cycles and remove #[path] nesting (phase 4B) ([389f042](https://github.com/B0R9F3D9/kerframe/commit/389f0425da3709e988f647ac05b0ee4022dcb5ce))
* **ui:** break module cycles and remove path nesting (phase 4B) ([ab1ac46](https://github.com/B0R9F3D9/kerframe/commit/ab1ac46326b25cf1944a29ae3f6bea270680f680))
* **ui:** clean 4B artifacts and decompose large modules (phase 4C) ([660cd5b](https://github.com/B0R9F3D9/kerframe/commit/660cd5b018a523a37c12ce6c8cae922f06341904))
* **ui:** clean phase 4B artifacts and decompose large modules (phase 4C) ([2ebe5be](https://github.com/B0R9F3D9/kerframe/commit/2ebe5be1ce3ce29b4ff82a76e8b9128a2468e1d3))
* **ui:** normalize app module dirs, isolate runtime cycle, group widgets and domain models ([0f39140](https://github.com/B0R9F3D9/kerframe/commit/0f39140f38c70deee5c2528bdca8ea229febcce3))
* **ui:** normalize kerframe-ui topology (phase 4A) ([3fdc3f5](https://github.com/B0R9F3D9/kerframe/commit/3fdc3f561e25031d8b8a80d71eea87658bb49bf3))
* **ui:** normalize kerframe-ui topology (phase 4A) ([70d3f7b](https://github.com/B0R9F3D9/kerframe/commit/70d3f7b91e6aef190393d4634ec7a854a7e4f0cb))
* **ui:** reorganize modules, encapsulate browser/media state, split tests, remove real-clock waits ([e5c3dae](https://github.com/B0R9F3D9/kerframe/commit/e5c3dae503e2033ff6c7c335be8efecc47865529))
* **ui:** share explorer benchmark redraw logic for all-feature Clippy ([60812aa](https://github.com/B0R9F3D9/kerframe/commit/60812aab3717a0c45fa1fb0233d019aea1646c7b))
* wave 2 crate boundaries (render without FFmpeg, session services) ([e80eaf0](https://github.com/B0R9F3D9/kerframe/commit/e80eaf0a0b8209e59bdca66c8c052e4f271d8e7d))

## [Initial development](https://github.com/B0R9F3D9/kerframe/commits/949c5c0429304bdc7c09a1f856f6b99520e47d70)

### Added

- Core project model, `.kerframe.json` schema v1, typed `EditCommand`/`PropertyChange`/`AnimatedProperty`, transactions, structurally shared `Undo/Redo`, coalescing, and history API.
- Nine-crate Rust workspace with an enforced acyclic dependency graph (`make check-dag`), FFmpeg 8 bindings/build setup, and cross-platform CI on software GPU adapters (`WARP`, `llvmpipe`, Metal).
- Media pipeline: probe, VFR/PTS index, hardware and CPU decoding, frame cache, decode scheduler, Audio Conform cache, `.peaks`, preview/filmstrip thumbnails (`.tpack`), proxy generation, and Fast Lossless remux.
- GPU compositor on `wgpu`: linear `Rgba16Float` pipeline, color conversion and LUT support, WGSL shaders, output tiers (Tier 1/2/3), native `MediaEncoder` export/muxing on an isolated `GpuContext`, progress/cancellation, and export presets.
- Audio engine: planar `f32` mixer, `rubato`/varispeed resampling, `cpal` playback with lock-free `rtrb`, master clock, DSP chain (EQ, compressor, gate, limiter, ducking), micro-fades/crossfades, LUFS meter, and 2-pass loudness normalization.
- Desktop editor (`iced`): multi-track timeline with GPU waveforms and filmstrip, player/preview, on-canvas gizmos, inspector, media pool/explorer, settings, command palette, themes, HUD/telemetry drawer, background jobs, export window, and crash recovery.
- Live MCP server: local IPC and authenticated loopback transport, `McpHost`, project state and editing tools, asset/subtitle import, audio analysis, frame/contact-sheet rendering, export controls, and agent edit highlighting.
- CLI commands: `editor`, `render`, `probe`, `encoders`, `doctor`, and `bench`.
- Embedded Geist fonts, Lucide icon font, built-in themes, and user theme/preset persistence.
- Architecture, schema, media/render, design-system, MCP, and roadmap documentation, plus this changelog.

### Changed

- Refactored crates into domain modules: session services, standalone design kit, UI topology, and shader co-location.
- Unified preview/export GPU contracts, validation locking, native probe/export paths, encoder capability probing, and codec option validation.
- Improved timeline ergonomics, live audio gain overrides, undo coalescing, 5-tab inspector, export modal progressive disclosure, and settings UI.
- Simplified and deduplicated documentation, translated it to English, and synced contracts with implementation.

### Fixed

- Audio clock publication, journal replay, autosave ordering, and recovery across GPU restarts.
- Preview synchronization/lookahead, HUD frame-budget pacing, macOS sRGB Metal layer, cursor/design regressions, and command palette review findings.
- FFmpeg option validation, `moov` reserve and `faststart` fallback, codec probe races, and export cancellation/finalization edge cases.
- CI/UTF-8 checks, Windows MSVC and Linux VAAPI/OpenH264 build issues, and macOS quit/termination handling.
- Documentation contract mismatches and broken cross-references.

### Removed

- Legacy `ffmpeg` CLI dependency from runtime, probe, and export paths.
- Stray root output file and unused vendored dependencies.
- Duplicated documentation blocks, hardware-specific hardcoding, and outdated status notes.
