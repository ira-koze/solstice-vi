@echo off
setlocal
title Solstice Studio - Solstice VI

set "LAUNCHER_EXE="
if exist "%~dp0Solstice-Launcher.exe" set "LAUNCHER_EXE=%~dp0Solstice-Launcher.exe"
if not defined LAUNCHER_EXE if exist "%~dp0..\Solstice-Launcher.exe" set "LAUNCHER_EXE=%~dp0..\Solstice-Launcher.exe"

if not defined LAUNCHER_EXE goto :fallback_python
if /I "%~1"=="--self-test" goto :launcher_sync
start "" "%LAUNCHER_EXE%" %*
exit /b 0

:launcher_sync
start "" /WAIT "%LAUNCHER_EXE%" %*
exit /b %ERRORLEVEL%

:fallback_python
set "STUDIO_DIR=%~dp0"
if exist "%~dp0Solstice-Studio\solstice_studio.py" set "STUDIO_DIR=%~dp0Solstice-Studio"
if /I "%~1"=="--self-test" goto :python_sync

where pythonw >nul 2>&1
if not errorlevel 1 (
    start "" pythonw -B "%STUDIO_DIR%\solstice_studio.py" %*
    exit /b 0
)
where py >nul 2>&1
if not errorlevel 1 (
    py -3 -B "%STUDIO_DIR%\solstice_studio.py" %*
    goto :done
)
where python >nul 2>&1
if not errorlevel 1 (
    python -B "%STUDIO_DIR%\solstice_studio.py" %*
    goto :done
)
goto :no_python

:python_sync
where py >nul 2>&1
if not errorlevel 1 (
    py -3 -B "%STUDIO_DIR%\solstice_studio.py" %*
    exit /b %ERRORLEVEL%
)
where python >nul 2>&1
if not errorlevel 1 (
    python -B "%STUDIO_DIR%\solstice_studio.py" %*
    exit /b %ERRORLEVEL%
)

:no_python
echo [Solstice Studio] Python 3.10+ not found on PATH. Install Python 3 from python.org and retry.
pause
exit /b 1

:done
if errorlevel 1 pause
endlocal
