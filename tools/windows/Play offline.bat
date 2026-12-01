@echo off
rem Joins a server without signing in. Only works on offline-mode servers,
rem such as the one "Start test server.bat" runs. Hypixel will refuse it.
set NAME=
set /p NAME=Player name [Tester]: 
if "%NAME%"=="" set NAME=Tester
set SERVER=
set /p SERVER=Server address [127.0.0.1]: 
if "%SERVER%"=="" set SERVER=127.0.0.1
"%~dp0skyblockclient.exe" %SERVER% --offline %NAME%
pause
