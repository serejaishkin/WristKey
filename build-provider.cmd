@echo off
rem VS18 Community has an empty lib dir and a broken vcvars (missing
rem vcvarsall.bat); use the VS2022 BuildTools toolchain instead.
set "VS=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207"
set "SDK=C:\Program Files (x86)\Windows Kits\10"
set "SDKVER=10.0.26100.0"
set "INCLUDE=%VS%\include;%SDK%\Include\%SDKVER%\ucrt;%SDK%\Include\%SDKVER%\um;%SDK%\Include\%SDKVER%\shared"
set "LIB=%VS%\lib\x64;%SDK%\Lib\%SDKVER%\ucrt\x64;%SDK%\Lib\%SDKVER%\um\x64"
set "PATH=%VS%\bin\Hostx64\x64;%PATH%"
cd /d "%~dp0"
rem cmake is often not on PATH: look in the usual places (VS bundled, standalone, scoop/choco).
where cmake >nul 2>&1 || for %%D in (
    "%ProgramFiles%\CMake\bin"
    "%ProgramFiles(x86)%\CMake\bin"
    "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
    "%ProgramFiles%\Microsoft Visual Studio\2022\Community\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
    "%ProgramFiles%\Microsoft Visual Studio\2022\Professional\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
    "%ProgramFiles%\Microsoft Visual Studio\18\Community\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
    "%LOCALAPPDATA%\Programs\CMake\bin"
    "%USERPROFILE%\scoop\shims"
    "%ProgramData%\chocolatey\bin"
) do if exist "%%~D\cmake.exe" set "PATH=%%~D;%PATH%"
where cmake >nul 2>&1 || (
    echo [!] cmake not found. Install: winget install Kitware.CMake  ^(then reopen the terminal^)
    set "RC=9009"
    goto :done
)
cmake -S windows-credential-provider -B windows-credential-provider\build -A x64 && cmake --build windows-credential-provider\build --config Release
set "RC=%ERRORLEVEL%"
:done
echo.
echo ===== exit code: %RC% =====
pause
exit /b %RC%
