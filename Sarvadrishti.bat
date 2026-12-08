@echo off
rem Sarvadrishti: ek hi launcher. Check -> repair -> build -> download (poochh kar) -> chalao.
rem   Sarvadrishti.bat            Control Center kholo (sab kuch pehle theek karke)
rem   Sarvadrishti.bat phone      sirf phone chalu karo
rem   Sarvadrishti.bat setup      components install/repair
rem   Sarvadrishti.bat doctor     sirf check, kuch nahi badalta
rem   Sarvadrishti.bat stop       phone band karo
rem   Sarvadrishti.bat logs       chalte phone ke live events
rem   Sarvadrishti.bat test       tests chalao
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\run.ps1" %*
set RC=%ERRORLEVEL%
if not "%RC%"=="0" if not defined SARVADRISHTI_NONINTERACTIVE pause
exit /b %RC%
