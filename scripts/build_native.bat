@echo off
setlocal EnableExtensions
set "ROOT=%~dp0.."
where cargo >nul 2>nul
if errorlevel 1 (
  echo ERROR: Rust Cargo is missing. Install Rust stable first.
  exit /b 127
)
cargo ndk --version >nul 2>nul
if errorlevel 1 (
  echo ERROR: cargo-ndk is missing. Run: cargo install cargo-ndk
  exit /b 127
)
if not defined ANDROID_NDK_HOME (
  if defined ANDROID_SDK_ROOT (
    for /f "delims=" %%D in ('dir /b /ad "%ANDROID_SDK_ROOT%\ndk" 2^>nul ^| sort') do set "ANDROID_NDK_HOME=%ANDROID_SDK_ROOT%\ndk\%%D"
  )
)
if not defined ANDROID_NDK_HOME (
  echo ERROR: Set ANDROID_NDK_HOME or ANDROID_SDK_ROOT.
  exit /b 2
)
if not exist "%ANDROID_NDK_HOME%" (
  echo ERROR: NDK directory does not exist: %ANDROID_NDK_HOME%
  exit /b 2
)
if not exist "%ROOT%\app\src\main\jniLibs" mkdir "%ROOT%\app\src\main\jniLibs"
pushd "%ROOT%\native"
cargo ndk -t arm64-v8a -o "%ROOT%\app\src\main\jniLibs" build --release
set "RESULT=%ERRORLEVEL%"
popd
exit /b %RESULT%
