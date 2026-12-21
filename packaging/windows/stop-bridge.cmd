@echo off
setlocal
rem Stops only the MoonBase Bridge (and its ffmpeg) that run from the folder of this script.
rem Zatrzymuje tylko MoonBase Bridge (i jego ffmpeg) uruchomiony z folderu tego skryptu.
rem Use /y to skip the question. / Z parametrem /y bez pytania.
set "MBB_DIR=%~dp0"
if /i "%~1"=="/y" goto stop
echo This closes MoonBase Bridge from this folder at once. A running stream is cut. Stop it in Studio first.
echo To zamyka MoonBase Bridge z tego folderu od razu. Trwajaca transmisja sie urwie. Najpierw zatrzymaj ja w Studio.
choice /C YN /M "Close / Zamknac"
if errorlevel 2 exit /b 0
:stop
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$d=[IO.Path]::GetFullPath($env:MBB_DIR).TrimEnd('\'); $find={ @(Get-CimInstance Win32_Process | Where-Object { ($_.Name -ieq 'moonbase-bridge.exe' -or $_.Name -ieq 'ffmpeg.exe') -and $_.ExecutablePath -and ([IO.Path]::GetDirectoryName($_.ExecutablePath) -ieq $d) }) }; $p=& $find; foreach ($x in $p) { Stop-Process -Id $x.ProcessId -Force -ErrorAction SilentlyContinue }; foreach ($x in $p) { Wait-Process -Id $x.ProcessId -Timeout 15 -ErrorAction SilentlyContinue }; $left=(& $find).Count; if ($left -gt 0) { Write-Host ('Still running: ' + $left); exit 1 }; Write-Host ('Stopped: ' + $p.Count); exit 0"
set "RC=%errorlevel%"
if /i not "%~1"=="/y" pause
exit /b %RC%
