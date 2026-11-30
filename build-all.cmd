@echo off
rem ============================================================================
rem  build-all.cmd -- one-shot build: Credential Provider DLL + Tauri app/installer
rem
rem    build-all.cmd              DLL + app
rem    build-all.cmd clean        wipe the DLL build dir first
rem    build-all.cmd rfcomm       also build the daemon with Bluetooth RFCOMM support
rem    build-all.cmd register     afterwards run register-cp.cmd (asks for UAC)
rem    flags combine:  build-all.cmd clean rfcomm register
rem  From Git Bash:  cmd //c build-all.cmd
rem ============================================================================
setlocal EnableExtensions
set "ROOT=%~dp0"
set "CLEAN=" & set "RFC=" & set "REG="
:args
if "%~1"=="" goto go
if /i "%~1"=="clean" set "CLEAN=clean"
if /i "%~1"=="rfcomm" set "RFC=-- --features wristkey-daemon/rfcomm"
if /i "%~1"=="register" set "REG=1"
shift
goto args
:go
echo === [1/3] Credential Provider DLL ===
call "%ROOT%build-dll.cmd" %CLEAN%
if errorlevel 1 ( echo [!] DLL build failed & exit /b 1 )
echo === [2/3] Tauri app + installer ===
call "%ROOT%build-installer.cmd" %RFC%
if errorlevel 1 ( echo [!] Tauri build failed & exit /b 1 )
echo === [3/3] Done ===
echo DLL : %ROOT%windows-credential-provider\build\Release\WristKeyCredentialProvider.dll
echo EXE : %ROOT%desktop\tauri\src-tauri\target\release\wristkey-tauri.exe
echo MSI : %ROOT%desktop\tauri\src-tauri\target\release\bundle
if defined REG call "%ROOT%register-cp.cmd"
exit /b 0
