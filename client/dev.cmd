@echo off
rem Lance Papote en mode developpement (la fenetre se recharge quand on modifie l'interface).
rem Utilisation : double-clic sur ce fichier, ou dans un terminal :  .\dev.cmd
cd /d "%~dp0"
rem Ajoute Rust et Node au PATH, au cas ou le terminal a ete ouvert avant leur installation
set "PATH=%PATH%;%USERPROFILE%\.cargo\bin;C:\Program Files\nodejs"
if not exist node_modules call npm install
call npm run dev
