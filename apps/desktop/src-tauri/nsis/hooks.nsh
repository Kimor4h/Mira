!macro NSIS_HOOK_PREINSTALL
  ${If} ${FileExists} "$INSTDIR\mira.exe"
    nsExec::ExecToLog '"$INSTDIR\mira.exe" daemon stop'
    Pop $0
    Sleep 200
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\mira.exe"
    nsExec::ExecToLog '"$INSTDIR\mira.exe" daemon stop'
    Pop $0
    Sleep 200
  ${EndIf}
  ; Remove the per-user Run entry only on a real uninstall (not an in-place upgrade)
  ; and only when it still points to this installation's mira.exe.
  ${If} $UpdateMode <> 1
    ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MiraLyraDaemon"
    ${If} $1 == '"$INSTDIR\mira.exe" daemon start'
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MiraLyraDaemon"
    ${EndIf}
  ${EndIf}
!macroend
