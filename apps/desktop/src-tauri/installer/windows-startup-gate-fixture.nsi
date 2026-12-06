Unicode true
!pragma warning error 6000
Name "Private AI Proxy startup gate fixture"
OutFile "${OUTPUT}"
SilentInstall silent
RequestExecutionLevel user

!include "LogicLib.nsh"
!include "FileFunc.nsh"

!ifdef PAP_CLI_STUB
Section
  ReadEnvStr $0 "PAP_TEST_STOP_CALLS"
  ${If} $0 != ""
    ${GetParameters} $1
    FileOpen $2 "$0" a
    FileSeek $2 0 END
    FileWrite $2 "$1$\r$\n"
    FileClose $2
  ${EndIf}
  ReadEnvStr $0 "PAP_TEST_CLI_PID"
  ${If} $0 != ""
    FileOpen $1 "$0" w
    System::Call 'kernel32::GetCurrentProcessId() i.r2'
    FileWrite $1 "$2"
    FileClose $1
    Sleep 120000
  ${EndIf}
  SetErrorLevel 7
SectionEnd
!else
!include "MUI2.nsh"
!include "StrFunc.nsh"
${StrCase}
!addincludedir "${HOOKS_DIR}"
!include "windows.nsh"

; Tauri declares these after loading the hooks.
Var PassiveMode
Var UpdateMode
!define PRODUCTNAME "Private AI Proxy startup gate fixture"
!define UNINSTKEY "${MANUPRODUCTKEY}"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section
  StrCpy $PassiveMode 0
  ReadEnvStr $INSTDIR "PAP_TEST_UPGRADE_DIR"
  ${If} $INSTDIR != ""
    StrCpy $UpdateMode 0
    SetOutPath $INSTDIR
    !insertmacro NSIS_HOOK_PREINSTALL
    FileOpen $R0 "$INSTDIR\private-ai-proxy.exe" w
    FileWrite $R0 "replaced"
    FileClose $R0
    !insertmacro PAP_RELEASE_LOCKS
    Return
  ${EndIf}
  !insertmacro PAP_ACQUIRE_STARTUP_LOCK
  ReadEnvStr $INSTDIR "PAP_TEST_CLI_DIR"
  ${If} $INSTDIR != ""
    !insertmacro NSIS_HOOK_POSTINSTALL
    Return
  ${EndIf}
  ReadEnvStr $R4 "PAP_GATE_ACQUIRED"
  ClearErrors
  FileOpen $R5 "$R4" w
  ${If} ${Errors}
    !insertmacro PAP_FAIL "Cannot write the startup gate acquired marker."
  ${EndIf}
  FileWrite $R5 "acquired"
  FileClose $R5

  ReadEnvStr $R4 "PAP_GATE_RELEASE"
  StrCpy $R5 450
pap_gate_wait:
  IfFileExists "$R4" pap_gate_release
  Sleep 100
  IntOp $R5 $R5 - 1
  IntCmp $R5 0 pap_gate_timeout pap_gate_wait pap_gate_wait
pap_gate_timeout:
  !insertmacro PAP_FAIL "Startup gate fixture release timed out."
pap_gate_release:
  !insertmacro PAP_RELEASE_LOCKS
SectionEnd
!endif
