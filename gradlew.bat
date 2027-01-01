@echo off
where gradle >nul 2>nul
if errorlevel 1 (
  echo Gradle not found. Install Gradle 8.13 and retry.
  exit /b 127
)
gradle %*
