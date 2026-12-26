!macro MACDOCK_CHECK_BINARY_LOCK path
  ; Windows denies write access while an executable image is mapped.
  ${If} ${FileExists} "${path}"
    System::Call 'kernel32::CreateFileW(w "${path}", i 0x40000000, i 7, p 0, i 3, i 0x80, p 0) p .r0'
    ${If} $0 P<> -1
      System::Call 'kernel32::CloseHandle(p r0)'
      StrCpy $0 0
    ${EndIf}
  ${Else}
    StrCpy $0 0
  ${EndIf}
!macroend

!macro MACDOCK_STOP_FAN_SERVICE
  ; Wait for the installed processes to release both binaries after restoring firmware control.
  !insertmacro MACDOCK_CHECK_BINARY_LOCK "$INSTDIR\slu-service.exe"
  ${If} $0 != 0
    DetailPrint 'Waiting for MacDock-Win to release fan control...'
    nsExec::Exec /TIMEOUT=6000 '"$INSTDIR\slu-service.exe" stop'
    Pop $0
  ${EndIf}
  StrCpy $1 0
  ${Do}
    !insertmacro MACDOCK_CHECK_BINARY_LOCK "$INSTDIR\slu-service.exe"
    ${If} $0 = 0
      !insertmacro MACDOCK_CHECK_BINARY_LOCK "$INSTDIR\static\hardware-monitor\MacDock.HardwareMonitor.exe"
    ${EndIf}
    ${If} $0 = 0
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $1 $1 + 1
  ${LoopUntil} $1 = 100
  ${If} $0 != 0
    nsis_tauri_utils::StrReplace "$(failedToKillApp)" "{{product_name}}" "MacDock-Win"
    Pop $0
    SetErrorLevel 1
    Abort $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ${If} ${FileExists} "$INSTDIR\static\hardware-monitor\MacDock.HardwareMonitor.exe"
    !insertmacro MACDOCK_STOP_FAN_SERVICE
  ${Else}
    StrCpy $1 "taskkill.exe /F /T /IM slu-service.exe"
    DetailPrint 'Exec: $1'
    nsExec::Exec $1
    Pop $0
  ${EndIf}

  StrCpy $1 "taskkill.exe /F /T /IM seelen-ui.exe"
  DetailPrint 'Exec: $1'
  nsExec::Exec $1
  Pop $0

  ; Clean static folder to remove assets from previous versions
  DetailPrint 'Cleaning static folder from previous installation...'
  RMDir /r "$INSTDIR\static"

  DetailPrint 'Cleaning webview2 runtime from previous installation...'
  RMDir /r "$INSTDIR\runtime"

  File /a "${__FILEDIR__}\..\..\sluhk.dll"
  File /a "${__FILEDIR__}\..\..\SHA256SUMS"
  File /a "${__FILEDIR__}\..\..\SHA256SUMS.sig"

  ; Include PDB file only for nightly builds
  ${StrLoc} $0 "${VERSION}" "nightly" ">"
  ${If} $0 != ""
    File /a "${__FILEDIR__}\..\..\seelen_ui.pdb"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Install the service
  DetailPrint 'Exec: slu-service.exe install'
  nsExec::Exec '"$INSTDIR\slu-service.exe" install'
  Pop $0
  ; Refresh file associations icons
  !insertmacro UPDATEFILEASSOC
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\static\hardware-monitor\MacDock.HardwareMonitor.exe"
    !insertmacro MACDOCK_STOP_FAN_SERVICE
  ${Else}
    DetailPrint 'Exec: slu-service.exe stop'
    nsExec::Exec '"$INSTDIR\slu-service.exe" stop'
    Pop $0
  ${EndIf}
  ; Remove the service
  DetailPrint 'Exec: slu-service.exe uninstall'
  nsExec::Exec '"$INSTDIR\slu-service.exe" uninstall'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$INSTDIR\sluhk.dll"
  Delete "$INSTDIR\SHA256SUMS"
  Delete "$INSTDIR\SHA256SUMS.sig"
  Delete "$INSTDIR\seelen_ui.pdb"

  ; Refresh file associations icons
  !insertmacro UPDATEFILEASSOC
!macroend
