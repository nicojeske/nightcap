; Nightcap's part of the uninstaller Tauri makes (bundle.windows.conf.json). This file is included before
; Tauri defines the program's name, so it is written out. Its "Delete the application data"
; box, off by default and set in a silent uninstall by /DELETEAPPDATA, here also takes the recordings and the
; settings: English.nsh is Tauri's with that one label changed. Nightcap itself does the work
; (`nightcap uninstall`), because the default root is the install folder: nothing here removes it recursively.
; The Run entry is Tauri's to delete: it is named like the product.

; The footage's size for the box's label, as `nightcap footage-size` says it.
Var NightcapFootage
!define MUI_CUSTOMFUNCTION_UNGUIINIT un.NightcapFootageSize

Function un.NightcapFootageSize
  nsExec::ExecToStack '"$INSTDIR\nightcap.exe" footage-size'
  Pop $0
  Pop $NightcapFootage
  ${If} $0 <> 0
    StrCpy $NightcapFootage "size unknown"
  ${EndIf}
FunctionEnd

; Before the uninstaller would kill a running Nightcap: it quits, so its Recording is written.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    ${If} $DeleteAppDataCheckboxState = 1
      ExecWait '"$INSTDIR\nightcap.exe" uninstall --delete-footage'
    ${Else}
      ExecWait '"$INSTDIR\nightcap.exe" uninstall --keep-footage'
    ${EndIf}
  ${EndIf}
!macroend

; The install folder stays while it holds footage; without any it goes.
!macro NSIS_HOOK_POSTUNINSTALL
  RMDir "$INSTDIR"
!macroend
