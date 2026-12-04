@echo off
REM Build script
setlocal enabledelayedexpansion
set "OUT=build\out"
if not exist "%OUT%" mkdir "%OUT%"
for %%f in (*.txt) do (
    echo Processing %%f
    copy "%%f" "%OUT%\" >nul
)
if errorlevel 1 goto :fail
call :log "done"
exit /b 0

:log
echo [%DATE%] %~1
goto :eof

:fail
echo failed
exit /b 1
