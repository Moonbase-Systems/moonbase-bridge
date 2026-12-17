@echo off
echo This closes MoonBase Bridge at once. A running stream is cut. Stop it in Studio first.
echo To zamyka MoonBase Bridge od razu. Trwajaca transmisja sie urwie. Najpierw zatrzymaj ja w Studio.
choice /C YN /M "Close / Zamknac"
if errorlevel 2 exit /b 0
"%SystemRoot%\System32\taskkill.exe" /F /IM moonbase-bridge.exe
pause
