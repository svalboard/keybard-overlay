; Paranoid mode gets its own Start menu entry: the same program, started with --paranoid.
!macro NSIS_HOOK_POSTINSTALL
  CreateShortcut "$SMPROGRAMS\Keybard Overlay Paranoid.lnk" "$INSTDIR\keybard-overlay.exe" "--paranoid"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$SMPROGRAMS\Keybard Overlay Paranoid.lnk"
!macroend
