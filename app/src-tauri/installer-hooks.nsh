; The driver for "Extend desktop": a ticked-by-default checkbox after installing, and a
; question when uninstalling. The app itself does the work, elevated (see vdisplay.rs).
Var DriverBox

; Set by the app once it has installed the driver.
!macro ReadDriverMark
  SetRegView 64
  ReadRegDWORD $1 HKLM "SOFTWARE\Lorikeet" "DisplayDriver"
!macroend

; A page between "installing" and "finish".
!macro NSIS_HOOK_PREFINISHPAGE
  Page custom DriverPage DriverPageLeave

  Function DriverPage
    ; Not for silent or passive installs, updates, or when it is already set up.
    IfSilent 0 +2
      Abort
    !insertmacro ReadDriverMark
    ${If} $PassiveMode = 1
    ${OrIf} $UpdateMode = 1
    ${OrIf} $1 = 1
      Abort
    ${EndIf}
    nsDialogs::Create 1018
    Pop $0
    ${If} $LANGUAGE = 1031
      !insertmacro MUI_HEADER_TEXT "Desktop erweitern" "Optionaler Bildschirmtreiber"
      ${NSD_CreateCheckbox} 0 0 100% 12u "Virtuellen Bildschirmtreiber installieren"
      Pop $DriverBox
      ${NSD_CreateLabel} 0 20u 100% 60u "Damit wird dein Apple TV zum zweiten Bildschirm. Es ist der quelloffene Virtual Display Driver (Drittanbieter, MIT-Lizenz). Windows fragt nach Administratorrechten. Du kannst das auch später in Lorikeet nachholen oder rückgängig machen."
    ${Else}
      !insertmacro MUI_HEADER_TEXT "Extend desktop" "Optional display driver"
      ${NSD_CreateCheckbox} 0 0 100% 12u "Install the virtual display driver"
      Pop $DriverBox
      ${NSD_CreateLabel} 0 20u 100% 60u "It lets your Apple TV be a second screen. This is the open-source Virtual Display Driver (third party, MIT license). Windows asks for administrator rights. You can also do this later in Lorikeet, or undo it there."
    ${EndIf}
    Pop $0
    ${NSD_Check} $DriverBox
    nsDialogs::Show
  FunctionEnd

  Function DriverPageLeave
    ${NSD_GetState} $DriverBox $0
    ${If} $0 = ${BST_CHECKED}
      ; A refused administrator prompt is not a failed installation.
      ClearErrors
      ExecShellWait "runas" "$INSTDIR\${MAINBINARYNAME}.exe" "--install-display-driver"
    ${EndIf}
  FunctionEnd
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro ReadDriverMark
  ${If} $UpdateMode <> 1
  ${AndIf} $1 = 1
    MessageBox MB_YESNO|MB_ICONQUESTION "Remove the virtual display driver too?$\r$\nAuch den virtuellen Bildschirmtreiber entfernen?" /SD IDNO IDNO +2
      ExecShellWait "runas" "$INSTDIR\${MAINBINARYNAME}.exe" "--remove-display-driver"
  ${EndIf}
!macroend
