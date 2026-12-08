@echo off
rem Double-click: xavd Control Center kholo. Pehli baar zaroorat ho to build karta hai.
setlocal
cd /d "%~dp0"
if not exist "target\release\xavd.exe" goto build
if not exist "target\release\xavd-open.exe" goto build
if not exist "control-center\target\release\xavd-control-center.exe" goto build
goto run

:build
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs and run this again. & pause & exit /b 1)
echo Building xavd for the first time. This takes a few minutes...
cargo build --release || goto fail
pushd control-center
cargo build --release || (popd & goto fail)
popd

:run
start "" "control-center\target\release\xavd-control-center.exe"
exit /b 0

:fail
echo Build failed. See the messages above.
pause
exit /b 1
