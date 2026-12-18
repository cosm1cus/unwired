; Unwired installer hooks (Tauri NSIS bundler, see tauri.installer.json).
;
; The bridge runs elevated from its protected copy in Program Files, so the installer
; can neither see it by path nor close it. Closing it any other way than from the tray
; leaves the virtual USB controller attached, so we ask the user to quit it instead.

!macro UNWIRED_WAIT_FOR_BRIDGE
  unwired_check:
  System::Call 'kernel32::OpenMutexW(i 0x00100000, i 0, w "Local\Unwired.Instance") p .r0'
  ${If} $0 P<> 0
    System::Call 'kernel32::CloseHandle(p r0)'
    IfSilent unwired_abort
    MessageBox MB_RETRYCANCEL|MB_ICONINFORMATION "Unwired is running.$\n$\nQuit it from its tray icon (right-click, Quit), then click Retry. Closing it any other way leaves the virtual controller attached." IDRETRY unwired_check
    unwired_abort:
    Abort
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro UNWIRED_WAIT_FOR_BRIDGE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro UNWIRED_WAIT_FOR_BRIDGE
  ; Not on an update: remove the scheduled tasks and the protected copy in Program Files
  ; (one UAC prompt). The bridge's own folder is handled by the uninstaller.
  ${If} $UpdateMode <> 1
    ExecShellWait "runas" "$INSTDIR\${MAINBINARYNAME}.exe" "--uninstall" SW_HIDE
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; "Delete the application data" also removes pairing keys, settings and logs,
  ; which live next to the exe.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    RMDir /r "$INSTDIR\data"
    RMDir /r "$INSTDIR\logs"
    RMDir /r "$INSTDIR\tools"
    RMDir "$INSTDIR"
  ${EndIf}
!macroend
