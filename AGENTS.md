# FileMover Entwicklerdokumentation

Dieses Dokument beschreibt die Architektur, Konventionen und Entwicklungsrichtlinien für FileMover.

## Architektur

FileMover ist eine in Rust geschriebene Windows-Hintergrundanwendung zur automatisierten Organisation von Dateiverzeichnissen. Das Projekt besteht aus einer Bibliothek mit der gesamten Logik und einem Binary mit der Oberfläche.

* **Hauptprozess (`src/main.rs`):** Installiert den Panic-Hook für das Crash-Log `filemover_crash.log` und startet die Oberfläche. Ein benannter Mutex pro Profil verhindert einen zweiten Prozess. Der zweite Start fordert die laufende Instanz über eine registrierte Fensternachricht auf, ihr Fenster zu zeigen. DPI-Awareness, visuelle Stile und Versionsinformationen stammen aus dem eingebetteten Manifest, das `build.rs` zusammen mit dem Icon einbindet.
* **Benutzeroberfläche (`src/gui.rs`):** Natives Win32-Fenster mit `native-windows-gui`, System-Tray-Icon mit Kontextmenü, sicherem Regel-Bearbeitungsmodus und manueller Positionierung der Controls in `layout`. Gruppenrahmen, Spin-Buttons, das farbige RichEdit-Log und die farbige Statuszeile entstehen als `RawControl` direkt über die Windows-API. Farbige Buttons zeichnet `draw_colored_button` über `NM_CUSTOMDRAW`. Hintergrund-Threads melden sich über einen Kanal und ein `Notice` beim UI-Thread, der als einziger Controls anfasst.
* **Anwendungskern (`src/app.rs`):** `FileMoverApp` validiert Regeln, hält sie mit der Konfiguration synchron und führt manuelle Verschiebevorgänge sowie Testläufe aus.
* **Konfiguration (`src/config.rs`):** Das Trait `ConfigStore` kapselt die Ablage. `RegistryStore` schreibt unter `HKCU\Software\FileMover\Config` und verwaltet den Autostart unter `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Das Werteformat entspricht der früheren Python-Version, damit bestehende Installationen ihre Regeln behalten. `MemoryStore` ist die isolierte Ablage für Tests.
* **Dateiverwaltung (`src/file_manager.rs`):**
  * `FileObserverManager`: Betreibt einen `notify`-Watcher pro Quellverzeichnis. Mehrere Regeln für denselben Quellordner teilen sich diesen Watcher. Ein Hintergrund-Thread startet alle 30 Sekunden Watcher für Quellordner, die erst später verfügbar werden.
  * `handle_event`: Verarbeitet Erstellungs-, Änderungs- und Umbenennungsereignisse. Letztere stellen sicher, dass abgeschlossene Browser-Downloads zuverlässig erkannt werden.
  * `FileQueueManager`: Verwaltet zeitverzögerte Aktionen in einem einzelnen Worker-Thread mit Wiederholungslogik für temporär gesperrte Dateien.
  * `MoveRule`: Führt Prüfungen auf Dateisperren, Erweiterungsfilter und automatische Kollisionsauflösung nach dem Muster `datei (1).ext` durch.
  * `move_into_folder`: Benennt über `MoveFileExW` ohne Ersetzen um, damit gleichzeitige Verschiebungen nie eine Zieldatei überschreiben. Über Laufwerksgrenzen hinweg entsteht zuerst eine Kopie mit der Endung `.filemover-part`, die erst nach vollständigem Schreiben ihren endgültigen Namen erhält.

## Isolierte Profile

Die Umgebungsvariable `FILEMOVER_PROFILE` lenkt Konfiguration und Autostart-Eintrag auf einen eigenen Registry-Zweig `HKCU\Software\FileMover-<Profil>` um. Jeder Start der echten Anwendung zu Testzwecken verwendet ein solches Profil, damit die Regeln einer produktiven Installation weder gelesen noch ausgeführt werden.

## Qualitätsstandards

* **Stilrichtlinien für Texte:** 
  * Keine dekorativen Emojis in Dokumentation, Menüs oder Meldungsdialogen. Die Symbole vor Gruppentiteln, Buttons, Statuszeile und Log-Zeilen des Hauptfensters sind ausdrücklich gewollt.
  * Keine Gedankenstriche im Fließtext.
  * Keine Wortpaare mit Kaufmanns-Und.
  * Keine Einschübe in Klammern.
* **Kommentare und Dokumentation:**
  * Kommentare ausschließlich für nicht offensichtliche Designentscheidungen, Workarounds oder komplexe Zusammenhänge einsetzen.
  * Selbsterklärender Code benötigt keine Begleitkommentare wie Abschnittstrenner oder Code-Nacherzählungen.
* **Linter und Formatierung:** 
  * Formatierung mit rustfmt über `cargo fmt`, statische Prüfung mit Clippy über `cargo clippy --all-targets -- -D warnings`.
* **Testausführung:**
  * `cargo test` führt die Integrationstests in `tests/integration.rs` aus. Sie arbeiten mit `MemoryStore` oder einem Wegwerfprofil der Registry und temporären Ordnern, um reale Produktivdaten des Nutzers zu schützen.
  * `scripts/e2e-test.ps1` bedient das Fenster und das Tray-Icon einer gebauten `FileMover.exe` über Fensternachrichten in einem isolierten Profil.
  * `scripts/installer-test.ps1` baut einen Test-Installer mit eigener Identität, installiert ihn für den aktuellen Benutzer, führt den End-to-End-Test gegen die installierte Anwendung aus und deinstalliert wieder.
  * Testprozesse werden ausschließlich über ihre Prozess-ID beendet, niemals über den Namen `FileMover.exe`.
* **Git-Hooks:**
  * Husky mit Pre-Commit-Hook `npm run check` für Clippy, Formatierung und Integrationstests.
  * Commit-Message-Prüfung auf Conventional Commits wie `feat:`, `fix:` oder `docs:`.
  * Pre-Push-Hook zur Absicherung des Push-Vorgangs.

## Build und Packaging

Die Versionsnummer steht in `Cargo.toml`, `VERSION` und `package.json`. Der Installer liest sie aus den Versionsinformationen der gebauten `FileMover.exe`.

1. **Standalone-Executable erstellen:**
   ```powershell
   cargo build --release --locked
   ```
   Das Ergebnis liegt unter `target\release\FileMover.exe` und benötigt keine Laufzeitbibliotheken.
2. **Setup-Installer erstellen:**
   ```powershell
   iscc installer.iss
   ```
3. **Release und Installer prüfen:**
   ```powershell
   npm run test:e2e
   npm run test:installer
   ```
