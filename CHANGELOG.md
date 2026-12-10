# Changelog

All notable changes to FileMover will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.0.0] - 2026-12-10

### Changed
- **Rust Rewrite:** FileMover is now a native Rust application. The executable shrinks to less than 1 MB, starts instantly and needs no bundled Python runtime.
- **Native Interface:** The window and the tray icon use the Windows API directly. The layout, labels and workflows of the previous interface are kept.
- **Toggle Buttons:** `AutoMove` and `Autostart` keep their state colors: green when active, red while AutoMove is paused and gray while Autostart is off.
- **Familiar Look:** Group titles, buttons and hints carry their symbols again, `Add Rule` and `Save` are blue, `Move Now` is green and the wait time has spin buttons.
- **Status Line:** The status line shows success in green, warnings in orange and errors in red.
- **Activity Log:** Log lines are colored by their kind and marked with a symbol. Headings of manual runs are bold.
- **Build Tooling:** `cargo`, rustfmt and Clippy replace PyInstaller and Ruff in the npm scripts, Git hooks and GitHub workflows.
- **Installer:** The setup reads its version from the built executable and uses the application icon.

### Added
- **Application Icon:** The executable, the window and the installer carry the folder icon that was previously only drawn in the tray.
- **Isolated Profiles:** The environment variable `FILEMOVER_PROFILE` redirects settings and the autostart entry to a separate registry branch for testing.
- **End-to-End Tests:** `scripts/e2e-test.ps1` drives the real window and tray icon, `scripts/installer-test.ps1` verifies installation, upgrade and removal with a test installer.
- **Rule Validation:** A rule without any valid file extension is rejected.
- **Edit Indicator:** The title of the rule form shows which rule is being edited.
- **Single Instance:** A second start shows the window of the running FileMover instead of running twice.
- **Late Source Folders:** A source folder that appears after the start, such as a network drive, is watched as soon as it is available.
- **Screenshots:** The README and the project page show the real application window.

### Fixed
- **Silent Uninstall:** The uninstaller no longer blocks on the configuration question when it runs silently and keeps the settings in that case.
- **Crash Log Location:** The crash log falls back to `%LOCALAPPDATA%\FileMover` when the installation folder is not writable.
- **Keyboard Navigation:** The Tab key moves through the controls in their visual order.
- **Name Collisions:** Two moves that finish at the same moment can no longer replace each other's file in the target folder.
- **Moves Across Drives:** A copy to another drive only gets its final name once it is complete, so an interrupted move leaves no truncated file.
- **Damaged Rule List:** Unreadable entries no longer discard the readable rules, and the original value is kept as `move_rules_backup`.
- **Failed Saves:** A rule change that cannot be stored is not applied, so the list always matches what FileMover does.
- **Locked Files:** A file that another program only reads is no longer treated as locked.
- **Uninstall:** An autostart entry created with the button in the application is removed as well.

### Compatibility
- Rules, wait time and the AutoMove state are read from the same registry values as before, so an upgrade keeps the existing configuration.

## [1.1.3] - 2026-10-27

### Fixed
- **Rule Editing:** A failed edit no longer deletes the original rule. The new configuration is validated before it replaces the old one.
- **AutoMove Button:** The toggle now reflects the saved state after a restart.
- **Folder Comparison:** Source and target folders are compared case-insensitively, which prevents an endless rename loop for identical folders.
- **Queue Cleanup:** Removing or editing a rule cancels its pending moves.
- **Incomplete Downloads:** Further writes restart the wait time, and files are held while a browser temp file such as `.part` or `.crdownload` still exists.

### Changed
- **Dependencies:** Upgraded `pyinstaller` (>=6.22.3).

## [1.1.2] - 2026-08-07

### Fixed
- **System Tray Quit Action:** Resolved background thread deadlock and Tkinter thread-safety issues during application shutdown.
- **File Lock Timestamp Preservation:** Fixed file lock check (`_is_file_unlocked`) altering `mtime` and causing infinite watchdog trigger loops.
- **PyInstaller Specification:** Updated `move.spec` path resolution (`pathex`) to relative directory for portable multi-platform builds.
- **Installer Build Script:** Updated Inno Setup installer metadata (`installer.iss`) for v1.1.0 build generation.

### Security
- **Dependencies:** Upgraded `watchdog` (>=6.0.0), `Pillow` (>=12.3.0), and `pyinstaller` (>=6.21.0).

### Fixed
- **System Tray Quit Action:** Resolved background thread deadlock and Tkinter thread-safety issues during application shutdown.
- **File Lock Timestamp Preservation:** Fixed file lock check (`_is_file_unlocked`) altering `mtime` and causing infinite watchdog trigger loops.

### Added
- **Comprehensive Integration Test Suite:** Added 8 end-to-end automated integration tests in `tests/test_integration.py` running on Python 3.13 / `uv`.
- **Validation:** Added validation preventing identical source and target folder configurations.
- **Extension Normalization:** Extensions without leading dots (e.g. `pdf`) are now automatically normalized to `.pdf`.

### Changed
- **Settings & Actions UI Redesign:** Grouped `Wait Time` setting with `Save` button, renamed `Auto-Move` to `AutoMove`, converted `Dry Run` mode to `Test Run` button, and removed redundant label parentheses.
- **CI/CD Integration:** Registered integration test suite execution in GitHub Actions build workflow.
- **Documentation:** Trimmed AI-generated slop from `README.md` and `index.html` for clearer, conciser documentation.

## [1.0.0] - 2025-10-22

### Added
- System tray integration for background operation
- Configurable delay-based file moving with timer per file
- Windows autostart functionality
- Real-time folder monitoring with watchdog
- Auto-Move toggle to enable/disable automatic moving
- Dry Run mode for testing without moving files
- Multiple move rules with file extension filtering
- Persistent configuration in Windows Registry
- Activity log in GUI
- Manual "Move Now" function for immediate moving
- File lock checking to prevent moving files in use
- Resizable GUI with expandable lists and logs
- Automatic crash logging for debugging
- Modern UI with color-coded status messages
- Queue status display for waiting files
- Windows installer (Inno Setup) with uninstaller
- GitHub Actions automated build pipeline
- Start menu shortcuts and optional desktop icon
- Registry cleanup option during uninstallation

### Technical
- Thread-safe architecture with tkinter in main thread and pystray in background thread
- Flag-based GUI control for cross-thread communication
- Registry-based configuration storage
- Individual timers for each queued file
- DPI-aware GUI for high-resolution displays
- Comprehensive error handling with user feedback

### Security
- Registry access validation on startup
- File lock checking before moving
- Safe error handling without data loss

[1.1.2]: https://github.com/1110101/FileMover/releases/tag/v1.1.2
[1.0.0]: https://github.com/1110101/FileMover/releases/tag/v1.0.0

