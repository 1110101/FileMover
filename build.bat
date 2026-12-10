@echo off
echo ========================================
echo   FileMover Build Script
echo ========================================
echo.

REM Check if the Rust toolchain is installed
cargo --version >nul 2>&1
if errorlevel 1 (
    echo Error: Rust is not installed or cargo is not in PATH
    echo Install it from https://rustup.rs
    pause
    exit /b 1
)

echo [1/3] Running tests...
cargo test --locked
if errorlevel 1 (
    echo Error: Tests failed! Build aborted.
    pause
    exit /b 1
)

echo.
echo [2/3] Building release executable...
cargo build --release --locked
if errorlevel 1 (
    echo Error: Release build failed
    pause
    exit /b 1
)

echo.
echo Standalone executable created: target\release\FileMover.exe

REM Locate Inno Setup Compiler
set "ISCC_PATH="
if exist "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe" set "ISCC_PATH=%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe"
if not defined ISCC_PATH if exist "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" set "ISCC_PATH=C:\Program Files (x86)\Inno Setup 6\ISCC.exe"
if not defined ISCC_PATH if exist "C:\Program Files\Inno Setup 6\ISCC.exe" set "ISCC_PATH=C:\Program Files\Inno Setup 6\ISCC.exe"

if defined ISCC_PATH (
    echo.
    echo [3/3] Building installer with Inno Setup...
    "%ISCC_PATH%" installer.iss
    if errorlevel 1 (
        echo Warning: Installer build failed.
    ) else (
        echo.
        echo Installer created in installer_output\
    )
) else (
    echo.
    echo [3/3] Inno Setup compiler not found. Skipping installer creation.
    echo To build the installer manually, install Inno Setup 6.
)

echo.
echo ========================================
echo   Build Finished!
echo ========================================
pause
