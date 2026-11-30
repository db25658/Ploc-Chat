; Papote s'appelle désormais Ploc. L'installeur de Ploc retire l'ancienne installation « Papote »
; (programme, raccourcis, entrée « Désinstaller »). Les données (comptes, clés, réglages) ne sont pas
; dans ce dossier mais dans le profil (identifiant org.papote.client) : Ploc les reprend telles quelles.
!macro PLOC_REMOVE_OLD DIR
  ${If} ${FileExists} "${DIR}\uninstall.exe"
  ${AndIf} "${DIR}" != "$INSTDIR"
    RMDir /r "${DIR}"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Sleep 1500 ; l'ancienne appli se ferme après avoir lancé la mise à jour
  !insertmacro PLOC_REMOVE_OLD "$LOCALAPPDATA\Papote"
  !insertmacro PLOC_REMOVE_OLD "$LOCALAPPDATA\Programs\Papote"
  Delete "$SMPROGRAMS\Papote.lnk"
  Delete "$SMPROGRAMS\Papote\Papote.lnk"
  RMDir "$SMPROGRAMS\Papote"
  Delete "$DESKTOP\Papote.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Papote"
!macroend
