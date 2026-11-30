@echo off
rem Build the MSI/NSIS installer via cargo tauri build.
rem Uses VS2022 BuildTools (VS18 Community is broken). MSVC/SDK versions are auto-detected.
rem Extra args go to `cargo tauri build`, e.g.:  build-installer.cmd -- --features wristkey-daemon/rfcomm
setlocal EnableExtensions
set "ROOT=%~dp0"
set "VSROOT=%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC"
set "SDK=%ProgramFiles(x86)%\Windows Kits\10"
set "VS="
for /f "delims=" %%D in ('dir /b /ad /o:n "%VSROOT%" 2^>nul') do set "VS=%VSROOT%\%%D"
set "SDKVER="
for /f "delims=" %%D in ('dir /b /ad /o:n "%SDK%\Include" 2^>nul') do if exist "%SDK%\Include\%%D\um\windows.h" set "SDKVER=%%D"
if not defined VS ( echo [!] VS2022 BuildTools MSVC not found under %VSROOT% & exit /b 1 )
if not defined SDKVER ( echo [!] Windows SDK not found under %SDK% & exit /b 1 )
set "INCLUDE=%VS%\include;%SDK%\Include\%SDKVER%\ucrt;%SDK%\Include\%SDKVER%\um;%SDK%\Include\%SDKVER%\shared"
set "LIB=%VS%\lib\x64;%SDK%\Lib\%SDKVER%\ucrt\x64;%SDK%\Lib\%SDKVER%\um\x64"
set "PATH=%VS%\bin\Hostx64\x64;%PATH%"
rem Bypass cc-rs vswhere detection (picks broken VS18 otherwise)
set "CC_x86_64_pc_windows_msvc=%VS%\bin\Hostx64\x64\cl.exe"
set "CXX_x86_64_pc_windows_msvc=%VS%\bin\Hostx64\x64\cl.exe"
cd /d "%ROOT%desktop" || exit /b 1
cargo tauri build %*
exit /b %ERRORLEVEL%
