@echo off
set "PATH=C:\Users\arrav\tools\mingw64\mingw64\bin;%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;%USERPROFILE%\.cargo\bin;%PATH%"
set "CARGO_HOME=%USERPROFILE%\.cargo"
set "RUSTUP_HOME=%USERPROFILE%\.rustup"
cd /d "%~dp0"
cargo build --release
if errorlevel 1 (
  echo BUILD FAILED
) else (
  echo BUILD OK: "%~dp0target\release\lapcare.exe"
)
