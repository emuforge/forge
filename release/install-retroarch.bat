@echo off
setlocal EnableExtensions EnableDelayedExpansion

rem Installs an emuforge libretro core (.dll + .info) from the folder beside this script
rem into RetroArch on Windows. Double-click in Explorer or pass a cores folder as %1.

set "SCRIPT_DIR=%~dp0"
set "CORE="
set "CORE_NAME="
set "INFO="
set "INFO_NAME="

for %%F in ("%SCRIPT_DIR%*_libretro.dll") do (
  if not defined CORE (
    set "CORE=%%~fF"
    set "CORE_NAME=%%~nxF"
  )
)
for %%F in ("%SCRIPT_DIR%*_libretro.info") do (
  if not defined INFO (
    set "INFO=%%~fF"
    set "INFO_NAME=%%~nxF"
  )
)

if not defined CORE (
  echo install-retroarch: no *_libretro.dll found beside this script ^(%SCRIPT_DIR%^)
  goto :fail
)

if not "%~1"=="" (
  call :install_pair "%~1" "%~1" "specified folder"
  goto :done
)
if defined RETROARCH_CORES (
  call :install_pair "%RETROARCH_CORES%" "%RETROARCH_CORES%" "RETROARCH_CORES"
  goto :done
)

set /a INSTALLED=0
call :check_base "%APPDATA%\RetroArch" "AppData"
call :check_base "C:\RetroArch-Win64" "RetroArch-Win64"
call :check_base "C:\RetroArch" "RetroArch"
call :check_base "%LOCALAPPDATA%\RetroArch" "LocalAppData"
call :check_base "%USERPROFILE%\scoop\apps\retroarch\current" "Scoop"
call :check_base "%ProgramFiles(x86)%\Steam\steamapps\common\RetroArch" "Steam"
call :check_base "%ProgramFiles%\Steam\steamapps\common\RetroArch" "Steam"

if %INSTALLED% EQU 0 (
  call :install_pair "%APPDATA%\RetroArch\cores" "%APPDATA%\RetroArch\info" "default RetroArch path"
  echo.
  echo Note: no existing RetroArch folder was found; created "%APPDATA%\RetroArch\cores" and "info".
  echo If your RetroArch is installed elsewhere, drag its cores folder onto this script or run:
  echo   "%~nx0" "C:\path\to\RetroArch\cores"
)
goto :done

:check_base
set "BASE=%~1"
set "LABEL=%~2"
if not exist "%BASE%" exit /b 0
set "CFG=%BASE%\retroarch.cfg"
set "CORES_DIR=%BASE%\cores"
set "INFO_DIR=%BASE%\info"
if exist "%CFG%" (
  call :read_cfg "%CFG%" libretro_directory "%BASE%" CORES_DIR
  call :read_cfg "%CFG%" libretro_info_path "%BASE%" INFO_DIR
)
call :install_pair "!CORES_DIR!" "!INFO_DIR!" "%LABEL%"
set /a INSTALLED+=1
exit /b 0

:read_cfg
set "RC_CFG=%~1"
set "RC_KEY=%~2"
set "RC_BASE=%~3"
set "RC_VAR=%~4"
for /f "usebackq tokens=1,* delims==" %%A in ("%RC_CFG%") do (
  set "K=%%~A"
  set "K=!K: =!"
  if /i "!K!"=="%RC_KEY%" (
    set "V=%%~B"
    for /f "tokens=* delims= " %%X in ("!V!") do set "V=%%X"
    set "V=!V:"=!"
    if not "!V!"=="" if /i not "!V!"=="default" (
      if "!V:~0,2!"==":\" set "V=%RC_BASE%\!V:~2!"
      if "!V:~0,2!"==":/" set "V=%RC_BASE%\!V:~2!"
      set "V=!V:/=\!"
      set "%RC_VAR%=!V!"
    )
    exit /b 0
  )
)
exit /b 0

:install_pair
set "IP_CORES=%~1"
set "IP_INFO=%~2"
set "IP_LABEL=%~3"
if not exist "%IP_CORES%" mkdir "%IP_CORES%"
copy /Y "%CORE%" "%IP_CORES%\%CORE_NAME%" >nul
echo Installed %CORE_NAME% -^> %IP_CORES% ^(%IP_LABEL%^)
if defined INFO (
  if not exist "%IP_INFO%" mkdir "%IP_INFO%"
  copy /Y "%INFO%" "%IP_INFO%\%INFO_NAME%" >nul
  echo Installed %INFO_NAME% -^> %IP_INFO%
)
exit /b 0

:done
if not defined EMUFORGE_NO_PAUSE if "%~1"=="" (
  echo.
  echo Done. Restart RetroArch if it is currently open.
  pause
)
exit /b 0

:fail
if not defined EMUFORGE_NO_PAUSE if "%~1"=="" pause
exit /b 1
