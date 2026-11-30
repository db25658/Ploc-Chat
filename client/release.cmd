@echo off
rem Fabrique les deux versions Windows de Papote, pretes a mettre en ligne :
rem   client\release\Papote-setup.exe     (installeur NSIS, sans droits administrateur)
rem   client\release\Papote-portable.exe  (un seul .exe ; donnees dans PapoteData a cote de lui)
rem   client\release\version.json         (version + empreintes SHA-256, affichees sur le site)
rem Avant chaque mise en ligne : augmente "version" dans src-tauri\tauri.conf.json (ex. 0.3.0 -> 0.3.1).
rem Utilisation : double-clic, ou dans un terminal :  .\release.cmd
setlocal
cd /d "%~dp0"
set "PATH=%PATH%;%USERPROFILE%\.cargo\bin;C:\Program Files\nodejs"
if not exist node_modules call npm install || goto :err
call npm run build || goto :err

set "OUT=release"
if exist "%OUT%" rmdir /s /q "%OUT%"
mkdir "%OUT%" || goto :err
set "SETUP="
for /f "delims=" %%f in ('dir /b /o:-d "src-tauri\target\release\bundle\nsis\*-setup.exe"') do if not defined SETUP set "SETUP=%%f"
if not defined SETUP (echo Installeur introuvable & goto :err)
copy /y "src-tauri\target\release\bundle\nsis\%SETUP%" "%OUT%\Papote-setup.exe" >nul || goto :err
copy /y "src-tauri\target\release\papote.exe" "%OUT%\Papote-portable.exe" >nul || goto :err

rem version.json : version de tauri.conf.json + SHA-256 des deux fichiers
powershell -NoProfile -Command ^
  "$v = (Get-Content 'src-tauri\tauri.conf.json' -Raw | ConvertFrom-Json).version;" ^
  "$s = (Get-FileHash '%OUT%\Papote-setup.exe' -Algorithm SHA256).Hash.ToLower();" ^
  "$p = (Get-FileHash '%OUT%\Papote-portable.exe' -Algorithm SHA256).Hash.ToLower();" ^
  "[ordered]@{version=$v; date=(Get-Date -Format 'yyyy-MM-dd'); setup_sha256=$s; portable_sha256=$p} | ConvertTo-Json | Set-Content '%OUT%\version.json' -Encoding utf8;" ^
  "Write-Host ('Version ' + $v); Write-Host ('setup    ' + $s); Write-Host ('portable ' + $p)" || goto :err

echo.
echo OK : fichiers prets dans client\%OUT%\  (Papote-setup.exe, Papote-portable.exe, version.json)
exit /b 0
:err
echo ECHEC de la fabrication.
exit /b 1
