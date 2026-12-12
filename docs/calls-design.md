# Design: Sprach- und Videoanrufe (Prompt 9)

Stand: 12.12.2026 · Status: **Entwurf zur Freigabe**, noch kein Code.

Kennzeichnung: **[geprüft]** = im Quelltext der Crates nachgesehen (`~/.cargo/registry`,
crates.io, GitHub-API). **[Annahme]** = plausibel, muss im Spike bestätigt werden.
**[Schätzung]** = Zahl ohne eigene Messung.

## 1. Ziel und Abgrenzung

- Anrufe, die mit **Element Call / Element X** zusammenspielen (MatrixRTC + LiveKit-SFU),
  für 1:1 und Gruppen. Rein in Rust plus die native WebRTC-Bibliothek, **kein eingebetteter
  Browser**, kein Element-Call-Widget.
- Hinter dem Cargo-Feature `calls`. Ohne das Feature bleibt Binary, RAM und Build exakt wie heute.
- Nicht im Umfang: die alten 1:1-Anrufe nach MSC2746 (`m.call.invite`, Peer-to-Peer).
  Element X und Element Call nutzen sie nicht mehr. Ein Zweitprotokoll verdoppelt den Aufwand.

## 2. Was MatrixRTC vom Client verlangt

MatrixRTC trennt Signalisierung (Matrix) und Medientransport (LiveKit-SFU).

| Baustein | Was der Client tun muss |
|---|---|
| **Mitgliedschaft** (MSC3401-neu / MSC4143) | Beim Beitreten State-Event `org.matrix.msc3401.call.member` mit State-Key `_@user:server_GERÄT_m.call` senden: `application: m.call`, `scope: m.room`, `device_id`, `focus_active` (`livekit`, `focus_selection: oldest_membership`), `foci_preferred` (LiveKit-Dienst-URL + Alias). Beim Verlassen leeren Inhalt senden. Teilnehmerliste = alle nicht abgelaufenen Mitgliedschaften. Neuere MSC4143-Fassung: statt State-Event ein „sticky event“ `m.rtc.member` (MSC4354). |
| **Absturzsicherheit** (MSC4140) | Zusätzlich ein *verzögertes* Leave-Event beim Server hinterlegen und regelmäßig „auffrischen“. Bricht der Client ab, entfernt der Server die Mitgliedschaft selbst. Ohne Serverunterstützung bleiben Geister-Teilnehmer bis zum `expires`-Zeitpunkt. |
| **Fokus-Ermittlung** (MSC4195) | LiveKit-JWT-Dienst finden: neu `GET /_matrix/client/v1/rtc/transports`, alt `rtc_foci` in `/.well-known/matrix/client`. Danach OpenID-Token vom Homeserver holen, beim JWT-Dienst (`lk-jwt-service`) gegen LiveKit-URL + JWT tauschen, mit LiveKit verbinden. Der JWT-Dienst prüft das OpenID-Token über die Föderations-API des Homeservers. |
| **Klingeln** (MSC4075, MSC4310) | Anrufer sendet `m.rtc.notification` mit `notification_type: ring` (1:1) bzw. `notification` (Gruppe). Ablehnen = `m.rtc.decline` mit Bezug auf die Benachrichtigung. Klingeln endet bei Annahme auf anderem Gerät (eigene Mitgliedschaft erscheint), Ablehnung, Auflegen oder Ablauf (`lifetime`). |
| **E2EE für Medien** | Jeder Teilnehmer erzeugt einen eigenen Medienschlüssel und verteilt ihn als Olm-verschlüsseltes To-Device-Event `io.element.call.encryption_keys` an alle Geräte im Anruf. Neuer Schlüssel bei Ein-/Austritt (Rotation, Indexwechsel). LiveKit verschlüsselt Frames mit AES-GCM; der Schlüssel wird pro Teilnehmer-Identität im `KeyProvider` gesetzt. Genaues Teilnehmer-Identitätsformat und Ratchet-Salz müssen gegen Element Call geprüft werden **[Annahme]**. |

### Was matrix-sdk 0.20 bereits liefert [geprüft]

- **Events (ruma-events 0.36, von matrix-sdk aktiviert):** `call::member` (Session- und Legacy-Mitgliedschaft, `Focus`/`LivekitFocus` mit `livekit_alias`/`livekit_service_url`, `ActiveFocus`), `rtc::notification` (`NotificationType::Ring`), `rtc::decline`. matrix-sdk schaltet `unstable-msc4075/4140/4143/4195/4310` ein.
- **Raumzustand (matrix-sdk-base `room/call.rs`):** `has_active_room_call()`, `active_room_call_participants()`, `is_device_in_active_room_call()`, `active_room_call_consensus_intent()` (Audio/Video-Absicht).
- **Klingeln (`matrix-sdk/src/room/calls.rs`):** `Room::make_decline_call_event()`, `Room::subscribe_to_call_decline_events()`.
- **Fokus:** `Client::discover_rtc_transports()` / `well_known_rtc_transports()` / `fetch_rtc_transports()` mit Cache, Typ `RtcTransport::{LiveKit, LegacyLiveKit}`.
- **OpenID:** `Account::request_openid_token()`.
- **Verzögerte Events:** `SendRawStateEvent::into_delayed()` (MSC4140).
- **To-Device-E2EE:** `Encryption::encrypt_and_send_raw_to_device()` – nur mit Feature `experimental-send-custom-to-device` (in `experimental-widgets` enthalten).
- **Sticky Events (MSC4354):** `Room::sticky_events()` hinter Feature `unstable-msc4354`, nur über Sliding Sync.
- **Nicht vorhanden:** Medien, LiveKit-Anbindung, Schlüsselverwaltung für Anrufe, Zustandsautomat für Ein-/Austritt. Das Widget-Modul (`widget/settings/element_call.rs`) bettet nur die Element-Call-Webapp ein und hilft uns nicht direkt. Es zeigt aber, welche Events und To-Device-Typen Element Call nutzt, und dient als Referenz.

**Fazit:** Signalisierung lässt sich vollständig mit matrix-sdk-APIs bauen (~1 500–2 500 Zeilen eigener Code **[Schätzung]**). Medien und E2EE-Frames kommen vom LiveKit-SDK.

## 3. Abhängigkeiten

| Crate | Version / Lizenz [geprüft] | Build | Binary [Schätzung] | RAM [Schätzung] |
|---|---|---|---|---|
| `livekit` (+ `libwebrtc`, `webrtc-sys`, `livekit-api`) | 0.13.0 / 0.5.0 / 0.4.0, Apache-2.0 | `webrtc-sys` lädt beim Build eine **vorkompilierte statische libwebrtc** von GitHub (Tag `webrtc-a6e4448`; Zip 156 MB Linux-x64, 114 MB Win-x64) und kompiliert eine C++-Brücke mit `cxx`. Benötigt **C++-Compiler** (Linux: g++/clang; Windows: MSVC, schon vorhanden) und unter Linux **glib/gio-Header** (`pkg-config`). X11/DRM/libva werden zur Laufzeit per `dlopen` geladen. `LK_CUSTOM_WEBRTC` erlaubt eine lokale Kopie (wichtig für Flatpak/AUR ohne Netz). TLS: Feature `rustls-tls-webpki-roots` statt `native` wählen, sonst OpenSSL. | **+20–30 MB** gestrippt (libwebrtc ist C++, profitiert kaum von Rust-LTO) | Außerhalb von Anrufen ≈ 0, wenn die PeerConnectionFactory erst beim ersten Anruf entsteht **[Annahme]**. Sprachanruf **+25–50 MB**. |
| `cpal` | 0.18.2 (bereits im Projekt), Apache-2.0 | – | 0 | Je Stream ein Thread, < 2 MB |
| Echo-Unterdrückung | in `libwebrtc` enthalten (`native/apm.rs`: AEC, Rauschunterdrückung, AGC) [geprüft] | – | 0 zusätzlich | < 5 MB |
| `nokhwa` (Kamera) | 0.10.11, Apache-2.0; Linux `input-v4l`, Windows `input-msmf` | Default-Feature `decoding` abschalten (MJPEG-Dekoder). Ob `v4l` bindgen/libclang braucht, ist ungeklärt **[Annahme: nein]**. Wird selten gepflegt (Risiko). | +0,5–1,5 MB | 720p-Kamera mit Puffern +10–20 MB |
| Bildschirmfreigabe | `libwebrtc::desktop_capturer` [geprüft]; Linux mit `allow_pipewire` (PipeWire + xdg-desktop-portal ScreenCast, also Wayland) und X11-Fallback; Windows DXGI/WGC **[Annahme]** | keine zusätzliche Abhängigkeit. Ob das vorkompilierte Archiv mit PipeWire gebaut wurde, prüft der Spike. | 0 zusätzlich | +20–40 MB während der Freigabe |
| Alternativen zur Bildschirmfreigabe | `xcap` 0.10.0 (MIT), `ashpd` 0.12.1 (MIT, Portal-Zugriff) | nur nötig, falls die libwebrtc-Variante versagt | +1–3 MB | ähnlich |
| `rtrb` o. ä. (lock-freier Ringpuffer für Audio-Callbacks) | MIT/Apache | – | < 50 KB | vernachlässigbar |

**Videoanruf** (720p senden + 1 Stream empfangen): **+40–80 MB**. Gruppen: je dekodiertem Videostream +10–20 MB. Alle RAM-Zahlen sind Schätzungen. Das Ziel von 150 MB im Leerlauf bleibt unberührt. Während eines Videoanrufs liegt Ferrolattice bei etwa 150–250 MB, Element Desktop braucht im Anruf ein Vielfaches davon.

Heutiges Release-Binary lokal: 16,1 MB (`target/release/ferrolattice`). Mit `calls` also etwa **40–45 MB**. Daraus folgen zwei Release-Varianten (siehe offene Fragen).

## 4. Architektur

### Feature und Module

- `ferrolattice-core/Cargo.toml`: `calls = ["dep:livekit", "dep:nokhwa", "matrix-sdk/experimental-send-custom-to-device"]`. `ferrolattice-app` bekommt ein Feature `calls = ["ferrolattice-core/calls"]` plus `cfg`-geschützte Slint-Teile (Ruf-Buttons sind ohne Feature unsichtbar über die Eigenschaft `AppState.calls-available`, damit `.slint` nicht doppelt gepflegt wird).
- CI: zusätzlich `clippy`/`test` mit `--features calls` auf beiden Plattformen. Der Download der libwebrtc wird gecacht.
- Neue Core-Module, alle unter `#[cfg(feature = "calls")]`:
  - `message/call.rs`: `CallCommand`, `CallEvent` und Payload-Structs (keine SDK-Typen, wie bei `message/crypto.rs`).
  - `call/signaling.rs`: Mitgliedschaft (State- bzw. Sticky-Event, verzögertes Leave mit Auffrischen), Klingeln/Ablehnen, Teilnehmerliste aus `RoomInfo`.
  - `call/focus.rs`: Transport-Ermittlung, OpenID → JWT, Fokuswahl (`oldest_membership`).
  - `call/keys.rs`: eigener Schlüssel, Rotation, Versand/Empfang von `io.element.call.encryption_keys` → `KeyProvider`. Schlüssel werden nie geloggt, im Speicher mit `zeroize`.
  - `call/media.rs`: LiveKit-`Room`, Tracks, Audio-Pipeline, Kamera, Bildschirmfreigabe, Video-Slots.
  - `call/devices.rs`: Geräteliste (cpal, nokhwa) und Auswahl; die Auswahl wird in `preferences.json` gespeichert.
  - `mock_call.rs` (Feature `mock`): simulierter Anruf mit Testbild und Sinuston für die UI-Arbeit.

### Commands und Events

`Command::Call(CallCommand)` und `Event::Call(CallEvent)`, analog zu `Crypto`:

```text
CallCommand
  Start { room_id, video: bool }            // 1:1 klingelt, Gruppe benachrichtigt
  Accept { room_id, video: bool }
  Decline { room_id }
  Hangup
  SetMicMuted(bool)
  SetCameraEnabled(bool)
  StartScreenShare / StopScreenShare        // Quelle wählt der System-Dialog (Portal)
  RefreshDevices
  SelectDevice { kind: Microphone|Speaker|Camera, id }
  SetDeviceTest(bool)                       // Pegelanzeige + Testton in den Einstellungen
  SetVideoFocus { participant: Option<id> } // steuert, welche Auflösung abonniert wird

CallEvent
  Devices(CallDevices)                      // Listen + aktuelle Auswahl
  RoomCall { room_id, participants: u32 }   // „Laufender Anruf – beitreten“ im Chat-Kopf
  Incoming { room_id, caller, video, expires_at }
  IncomingEnded { room_id, reason: AnsweredElsewhere|DeclinedElsewhere|CallerLeft|Timeout }
  State { room_id, state: Connecting|RingingOut|Connected|Reconnecting|Ended(EndReason) }
  Participants(Vec<ListDiff<CallParticipant>>) // id, Name, Avatar, muted, speaking, camera, screen, verified-Schlüssel
  VideoTrack { track: TrackId, slot: VideoSlot } / VideoTrackRemoved { track }
  InputLevel(f32)                           // nur während Gerätetest / Stummschalt-Hinweis
```

Neue `UserError`-Arten: `CallsUnsupportedByServer` (kein Transport), `CallConnectionFailed`,
`MicrophoneUnavailable`, `CameraUnavailable`, `ScreenShareDenied`, `CallKeyMissing`. Die Texte
sind übersetzt und laienverständlich.

**Videoframes laufen nicht über den Event-Kanal**, sonst würde die Bridge mit 30 Events/s pro
Stream geflutet. Stattdessen übergibt `VideoTrack` einmalig einen `VideoSlot`
(`Arc<Mutex<Option<RgbaFrame>>>` + Generationszähler, reiner Std-Typ ohne Slint). Der Core
überschreibt den Slot immer mit dem neuesten Frame, alte Frames werden verworfen. Der Typ ist
weiter Teil des typisierten Protokolls, nur die Nutzdaten sind geteilt.

### Threads

| Thread | Aufgabe |
|---|---|
| `ferrolattice-backend` (bestehend, current-thread tokio) | Matrix-Signalisierung: Mitgliedschaft, Klingeln, To-Device-Schlüssel, OpenID/JWT. Braucht den `Client`. |
| `ferrolattice-call` (neu, nur während eines Anrufs) | eigener tokio-Runtime (multi-thread, 2 Worker) für LiveKit-Signalisierung und Track-Streams. Kanäle zum Backend-Loop. Endet beim Auflegen, damit im Leerlauf nichts weiterläuft. |
| libwebrtc-intern | Netzwerk-, Worker- und Signaling-Thread sowie Codec-Threads, von WebRTC selbst verwaltet. |
| cpal-Aufnahme / -Wiedergabe | 10-ms-Frames bei 48 kHz über lock-freie Ringpuffer. Mikrofon → APM (`process_stream`) → `NativeAudioSource`. Entfernte `NativeAudioStream`s → Mixer → APM-Referenz (`process_reverse_stream`, nötig für die Echo-Unterdrückung) → Lautsprecher. Klingelton als erzeugter Ton über cpal, keine fremden Assets. |
| `ferrolattice-camera` | nokhwa blockierend lesen, mit libyuv (in libwebrtc) nach I420 wandeln → `NativeVideoSource`. |

### Video im Software-Renderer

- Pro empfangenem Track: I420 → **auf Zielgröße skalieren und nach RGBA wandeln in einem Schritt** (libyuv via `libwebrtc::native::yuv_helper`) im Call-Thread. Slint skaliert dann nichts mehr.
- Obergrenzen: Großansicht max. **1280×720 bei 15 fps**, Kacheln **480×270 bei 10–15 fps**, Selbstansicht **320×180 bei 15 fps**. Per LiveKit-Simulcast/Adaptive-Stream nur die passende Ebene abonnieren (`SetVideoFocus`). Gesendet werden 720p/24 fps mit Simulcast-Ebenen 360p/180p.
- UI: ein `Timer` (Intervall = FPS-Grenze, läuft nur während eines Anrufs) prüft die Generationszähler der Slots. Nur bei neuen Frames wird `Image::from_rgba8(SharedPixelBuffer)` gesetzt (eine Kopie, 720p ≈ 3,7 MB/Frame). Der Renderer zeichnet nur die betroffene Kachel neu.
- In Gruppen höchstens **6 Videokacheln** gleichzeitig dekodiert und angezeigt (Sprecher zuerst), die übrigen als Avatar.
- CPU-Budget **[Schätzung]**: 720p-Blit im Software-Renderer 2–5 ms/Frame. Bei 15 fps unkritisch, bei HiDPI-Vollbild messen.

### UI

- **Chat-Kopf:** Buttons Sprach- und Videoanruf (eigene Pfad-Icons in `Icons`). Läuft im Raum ein Anruf, erscheint stattdessen „Beitreten“ mit Teilnehmerzahl.
- **Eingehender Anruf:** Overlay mit Avatar, Name, „Sprachanruf“/„Videoanruf“, Buttons *Ablehnen*, *Annehmen*, *Mit Video annehmen*. Dazu Klingelton und Desktop-Benachrichtigung (Prompt 7: Tray, Notifications, Stummschalten pro Chat wird respektiert).
- **Im Anruf:** ersetzt die Chat-Spalte rechts (einspaltig: ganzes Fenster). Raster aus Kacheln (Avatar mit Initialen-Fallback, Name, Mikrofon-aus-Symbol, Sprecher-Rahmen in `Theme.accent`), Selbstansicht als Bild-in-Bild, Leiste mit Mikrofon, Kamera, Bildschirm, Geräte, Auflegen. Ein Schloss zeigt E2EE an.
- **Minimiert:** Wer zu einem anderen Chat wechselt, sieht eine schmale Anrufleiste oben in der Chatliste (Dauer, Mikrofon, Auflegen, zurück).
- **Geräte:** Einstellungsseite „Audio & Video“ (auch als Popup aus der Anrufleiste) mit Mikrofon samt Pegelanzeige, Lautsprecher samt Testton und Kamera samt Vorschau.
- Alle Texte mit `@tr()`, Farben nur aus `Theme`. Layout nach den lokalen Design-Referenzen, ohne Inhalte daraus.

## 5. Phasen

Vorab ein **Spike (2–4 Tage)**: Minimalprogramm mit `livekit` + `--features calls` bauen
(Linux + Windows). Dabei wird gemessen: Binary-Zuwachs, RAM im Sprachanruf, Konflikte zwischen
BoringSSL in libwebrtc und `aws-lc-sys` sowie libc++ (hermetisch) vs. System-libstdc++,
PipeWire-Bildschirmaufnahme im vorkompilierten Archiv, `/MT` vs. `/MD` unter MSVC. Anschließend
Interop: Verbindung zu einem Element-Call-Raum mit E2EE. **Abbruchkriterium:** Binary > 40 MB
Zuwachs oder ungelöste Link-Konflikte → zurück zur Alternative B (Abschnitt 6).

### Phase 1 – 1:1-Sprachanruf
- **Umfang:** Signalisierung (Mitgliedschaft, verzögertes Leave, Klingeln/Ablehnen), Fokus und JWT, LiveKit-Audio, E2EE-Schlüssel, cpal-Pipeline mit APM, Stummschalten, Geräteauswahl und -test, eingehender/ausgehender Anruf, Anrufleiste, Mock-Anruf, Systemzeilen im Verlauf („Anruf beendet, 4 Min.“).
- **Risiken:** Interop-Details (Identitätsformat, Schlüssel-Index, Fokuswahl) sind nur aus Element-Call-Quellen ableitbar. Echo-Unterdrückung mit cpal-Latenzen. Fehlende MSC4140-Unterstützung auf Servern.
- **Tests:** Unit-Tests für Zustandsautomat, Fokuswahl, Schlüsselrotation und Klingel-Ablauf (ohne Netz, mit `BackendConfig::in_dir`). Audio-I/O hinter einem Trait, im Test mit Sinusquelle und Puffersenke. Integrationstest (`#[ignore]`): zwei Backends, zwei Nutzer, A ruft B, B nimmt an, B empfängt dekodierbare (also korrekt entschlüsselte) Nicht-Stille, Auflegen räumt Mitgliedschaften auf. Manuell: Interop mit Element X / Element Call.
- **Aufwand [Schätzung]:** 3–4 Wochen inkl. Spike.

### Phase 2 – Video und Bildschirmfreigabe
- **Umfang:** nokhwa-Kamera, Video-Slots, Kachel/Bild-in-Bild, Simulcast-Abos, Bildschirmfreigabe (Portal-Dialog unter Wayland, Auswahl unter Windows/X11), Kamera-Vorschau in den Einstellungen.
- **Risiken:** CPU-Last im Software-Renderer, nokhwa-Pflegezustand und Kamera-Formate, Kamera im Flatpak (`--device=all` oder Kamera-Portal, betrifft Prompt 10), PipeWire-Unterstützung im Prebuilt.
- **Tests:** Testbild-Quelle statt Kamera und Prüfung, dass der Slot beim Gegenüber Frames der erwarteten Größe erhält. Konvertierungs- und Skalierungs-Unit-Tests. Manuelle CPU- und RAM-Messung (720p, 15 fps).
- **Aufwand [Schätzung]:** 2–3 Wochen.

### Phase 3 – Gruppenanrufe
- **Umfang:** N Teilnehmer, Benachrichtigung statt Klingeln, Raster mit Sprecher-Priorität, max. 6 Videos, Schlüsselverteilung an alle Geräte mit Rotation bei Wechseln, „Beitreten“ laufender Anrufe, Teilnehmerliste.
- **Risiken:** Rotations-Timing (kurze Lücken ohne Ton nach Beitritt), Last bei vielen Teilnehmern, Föderation des JWT-Dienstes (Fremdserver-Nutzer).
- **Tests:** Integrationstest mit drei Backends (Beitritt/Austritt, nach Austritt neuer Schlüssel). Last manuell mit LiveKit-CLI-Lastgenerator (`lk load-test`).
- **Aufwand [Schätzung]:** 1,5–2,5 Wochen.

### Testumgebung (docker compose)

Machbar mit drei Diensten in einer separaten `docker/compose.calls.yml`:
`livekit/livekit-server --dev` (Schlüssel `devkey`/`secret`, UDP-Ports lokal),
`ghcr.io/element-hq/lk-jwt-service` (LiveKit-URL/Key/Secret, Homeserver als „lokal“ eingetragen)
und Continuwuity mit `rtc_foci`/Transport-Konfiguration. Offen **[Annahme]**:

1. ob Continuwuity den Transport-Endpunkt bzw. `rtc_foci` in `.well-known` ausliefert,
2. ob MSC4140 (verzögerte Events) und MSC4354 (Sticky Events) unterstützt werden,
3. ob `lk-jwt-service` das OpenID-Token prüfen kann, obwohl `ALLOW_FEDERATION=false` gesetzt ist. Der Dienst fragt `/_matrix/federation/v1/openid/userinfo` ab. Eventuell muss Föderation im Testcontainer an bleiben (nur an 127.0.0.1 gebunden).

Fällt (1) oder (2) aus, testen wir gegen einen Synapse-Container mit denselben Diensten, nur für
die Anruf-Tests.

## 6. Risiken und Alternativen

| Risiko | Gegenmaßnahme |
|---|---|
| Build lädt ~150 MB Binärdatei aus dem Netz. Distro- und Flatpak-Builds sind offline. | `LK_CUSTOM_WEBRTC` mit vorab geladenem, gehashtem Archiv. Flatpak-Modul als Quelle. AUR: Release ohne `calls` oder `-bin`-Paket. |
| Binary +20–30 MB | Zwei Varianten: Standard mit Anrufen, „lite“ ohne. |
| Link-Konflikte C++ / TLS | im Spike klären, sonst Abbruchkriterium |
| MatrixRTC ist unstable (MSCs ändern sich, Sticky- vs. State-Mitgliedschaft) | Signalisierung in `call/signaling.rs` kapseln. Beide Formen lesen, die von Element Call bevorzugte Form schreiben. Bei jedem matrix-sdk-Update gegen Element Call testen. |
| Element-Call-Interop nicht spezifiziert (E2EE-Details) | Element-Call-Quellen als Referenz, früher Interop-Test |

**Alternativen:**
- **B – `webrtc-rs` (rein Rust, MIT/Apache) plus eigene LiveKit-Signalisierung:** kein C++, Zuwachs eher +5–10 MB **[Schätzung]**. Es fehlen aber Echo-Unterdrückung, ein VP8/H.264-Encoder (bräuchte libvpx/openh264, also wieder C), Simulcast-Logik und der LiveKit-Frame-Cryptor. Das wären Monate Mehraufwand und ein hohes Interop-Risiko.
- **C – Element Call in einer WebView:** laut Vorgabe ausgeschlossen. Zudem +100–300 MB RAM.
- **D – nur Legacy-1:1 (MSC2746):** inkompatibel mit Element X, keine Gruppen.

## 7. Empfehlung

Option A: **LiveKit Rust SDK (`livekit` 0.13) + matrix-sdk-Signalisierung**, strikt hinter
`calls`. Die Signalisierung baut auf den vorhandenen matrix-sdk-APIs auf. Medien, Echo-Unterdrückung,
Bildschirmaufnahme und Frame-E2EE kommen aus libwebrtc, zusätzlich braucht es nur nokhwa. Zuerst
ein kurzer Spike mit harten Abbruchkriterien (Größe, Link-Konflikte, Interop), dann Phasen 1–3
mit Freigabe nach jeder Phase. Video wird über einen „neuester Frame“-Slot mit festen
Auflösungs- und FPS-Grenzen eingebunden, damit der Software-Renderer bleiben kann.

## 8. Offene Fragen an dich

1. Ist **+20–30 MB Binary** und **~150–250 MB RAM während Videoanrufen** akzeptabel? Und sollen Releases **zwei Varianten** (mit/ohne Anrufe) bekommen, oder Anrufe nur als Opt-in-Build?
2. Ist der **Download einer vorkompilierten libwebrtc beim Build** in Ordnung (Auswirkung auf Flatpak/AUR in Prompt 10)?
3. **E2EE immer** einschalten (wie Element Call) oder nur in verschlüsselten Räumen?
4. Welche **echte Gegenstelle** für Interop-Tests? Element X / call.element.io mit einem Testkonto auf einem Server mit LiveKit (z. B. matrix.org) oder ein eigener Server?
5. Darf für die Anruf-Integrationstests **Synapse** als zweiter Testserver dazukommen, falls Continuwuity MSC4140/Transports nicht kann?
6. Reichen in Gruppen **max. 6 Videokacheln** und **720p/15 fps** als Anzeige-Obergrenze?
7. Brauchen wir die alten **Legacy-1:1-Anrufe (MSC2746)** überhaupt? Vorschlag: nein.
