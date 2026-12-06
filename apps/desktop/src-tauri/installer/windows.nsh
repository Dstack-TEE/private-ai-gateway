Var PapStartupLockHandle
Var PapStartupLockOverlapped
Var PapStartupLockHeld
Var PapInstanceLockHandle
Var PapInstanceLockOverlapped
Var PapInstanceLockHeld
Var PapLockPath
Var PapResumeMarker

!macro PAP_RESOLVE_RESUME_MARKER
  ReadEnvStr $PapResumeMarker "PAP_INSTALLER_RESUME_MARKER"
  ${If} $PapResumeMarker == ""
    InitPluginsDir
    StrCpy $PapResumeMarker "$PLUGINSDIR\pap-resume"
  ${EndIf}
!macroend

!ifdef MUI_INCLUDED
!define MUI_CUSTOMFUNCTION_GUIINIT PapExportResumeMarker
!define MUI_CUSTOMFUNCTION_ABORT PapWarnPendingResume

Function PapExportResumeMarker
  ${If} $UpdateMode != 1
    ; Tauri's maintenance page can run the old uninstaller before PREINSTALL.
    !insertmacro PAP_RESOLVE_RESUME_MARKER
    System::Call 'kernel32::SetEnvironmentVariableW(w "PAP_INSTALLER_RESUME_MARKER", w "$PapResumeMarker") i.R0'
    ${If} $R0 == 0
      DetailPrint "Could not pass the Private AI Proxy resume marker to the old uninstaller."
    ${EndIf}
  ${EndIf}
FunctionEnd

Function PapWarnPendingResume
  ${If} $PapResumeMarker != ""
  ${AndIf} ${FileExists} "$PapResumeMarker"
    MessageBox MB_ICONEXCLAMATION|MB_OK "Private AI Proxy protection is paused. Run the installer again and open Private AI Proxy to resume protection."
  ${EndIf}
FunctionEnd
!endif

!macro PAP_RELEASE_LOCK KIND
  ${If} $Pap${KIND}LockHeld == 1
    System::Call 'kernel32::UnlockFileEx(p $Pap${KIND}LockHandle, i 0, i 1, i 0, p $Pap${KIND}LockOverlapped)'
  ${EndIf}
  ${If} $Pap${KIND}LockHandle != ""
  ${AndIf} $Pap${KIND}LockHandle != -1
    System::Call 'kernel32::CloseHandle(p $Pap${KIND}LockHandle)'
  ${EndIf}
  ${If} $Pap${KIND}LockOverlapped != ""
    System::Free $Pap${KIND}LockOverlapped
  ${EndIf}
  StrCpy $Pap${KIND}LockHandle ""
  StrCpy $Pap${KIND}LockOverlapped ""
  StrCpy $Pap${KIND}LockHeld 0
!macroend

!macro PAP_RELEASE_LOCKS
  !insertmacro PAP_RELEASE_LOCK Instance
  !insertmacro PAP_RELEASE_LOCK Startup
!macroend

; The in-app updater stops the backend (UpdateRestart) and exits before it
; runs this installer with /UPDATE /R. Tauri relaunches the app only from
; .onInstSuccess, so an update that fails here would leave the app and the
; backend stopped, and agents pointed at a stopped Local API. Relaunch the
; installed app, which is unchanged before PREINSTALL succeeds, the same way:
; https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.13.0/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi#L509-L522
; Squirrel.Mac's ShipIt likewise launches the app "regardless of whether
; installation succeeds or fails":
; https://github.com/Squirrel/Squirrel.Mac/blob/4ad097499fab49c34755981aefaa66ffcd608d71/Squirrel/ShipIt-main.m#L177-L178
; Without /R, as when the app installs at Stop Background Service and Quit, it stays closed.
; Only Tauri's template defines MAINBINARYNAME, $UpdateMode and the
; nsis_tauri_utils plugin path; the startup-gate fixture compiles these hooks
; without them.
!macro PAP_RELAUNCH_AFTER_FAILED_UPDATE
  !ifdef MAINBINARYNAME
  ${If} $UpdateMode == 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ClearErrors
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R0
      DetailPrint "Relaunching the installed ${PRODUCTNAME} after the failed update."
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$R0"
    ${EndIf}
  ${EndIf}
  !endif
!macroend

!macro PAP_FAIL MESSAGE
  !insertmacro PAP_RELEASE_LOCKS
  DetailPrint "${MESSAGE}"
  SetErrorLevel 1
  ${If} ${Silent}
  ${OrIf} $PassiveMode == 1
    !ifndef __UNINSTALL__
      !insertmacro PAP_RELAUNCH_AFTER_FAILED_UPDATE
      !ifdef MUI_INCLUDED
        ; Quit skips the .onInstFailed callback.
        Call PapResumeAfterFailedInstall
      !endif
    !endif
    ; Tauri uses Quit for an immediate exit from its failed WebView2 update.
    ; https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.13.0/crates/tauri-bundler/src/bundle/windows/nsis/includes/webview2.nsh#L118-L123
    Quit
  ${EndIf}
  MessageBox MB_ICONSTOP|MB_OK "${MESSAGE}"
  Abort
!macroend

!macro PAP_ACQUIRE_LOCK KIND FILE ATTEMPTS BUSY_MESSAGE
  ${If} $Pap${KIND}LockHeld != 1
    ReadEnvStr $PapLockPath "PRIVATE_AI_PROXY_DATA_DIR"
    ${If} $PapLockPath == ""
      ReadEnvStr $PapLockPath "PRIVATE_AI_PROXY_HOME"
      ${If} $PapLockPath == ""
        ReadEnvStr $PapLockPath "APPDATA"
        ${If} $PapLockPath == ""
          !insertmacro PAP_FAIL "APPDATA is not set, so the background service lock cannot be located."
        ${EndIf}
        StrCpy $PapLockPath "$PapLockPath\${BUNDLEID}"
      ${Else}
        StrCpy $PapLockPath "$PapLockPath\.private-ai-proxy"
      ${EndIf}
    ${EndIf}
    ClearErrors
    CreateDirectory "$PapLockPath"
    ${If} ${Errors}
      !insertmacro PAP_FAIL "Cannot create the Private AI Proxy data directory at $PapLockPath."
    ${EndIf}
    StrCpy $PapLockPath "$PapLockPath\${FILE}"

    System::Call 'kernel32::CreateFileW(w "$PapLockPath", i 0xC0000000, i 7, p 0, i 4, i 0x80, p 0) p.R0 ?e'
    Pop $R2
    StrCpy $Pap${KIND}LockHandle $R0
    ${If} $R0 == -1
      !insertmacro PAP_FAIL "Cannot open the background service lock at $PapLockPath (Windows error $R2)."
    ${EndIf}

    System::Call '*(p 0, p 0, i 0, i 0, p 0) p.R0'
    ${If} $R0 == 0
      !insertmacro PAP_FAIL "Cannot allocate the background service lock state."
    ${EndIf}
    StrCpy $Pap${KIND}LockOverlapped $R0

    StrCpy $R3 ${ATTEMPTS}
    ${Do}
      ; Byte zero overlaps Rust File::try_lock's whole-file lock. Never delete the lock file.
      System::Call 'kernel32::LockFileEx(p $Pap${KIND}LockHandle, i 3, i 0, i 1, i 0, p $Pap${KIND}LockOverlapped) i.R0 ?e'
      Pop $R2
      ${If} $R0 != 0
        StrCpy $Pap${KIND}LockHeld 1
        ${ExitDo}
      ${EndIf}
      ${If} $R2 != 33
        !insertmacro PAP_FAIL "Cannot acquire the background service lock at $PapLockPath (Windows error $R2)."
      ${EndIf}
      IntOp $R3 $R3 - 1
      ${If} $R3 == 0
        !insertmacro PAP_FAIL "${BUSY_MESSAGE}"
      ${EndIf}
      Sleep 100
    ${Loop}
    DetailPrint "Acquired the Private AI Proxy background service lock at $PapLockPath."
  ${EndIf}
!macroend

!macro PAP_ACQUIRE_STARTUP_LOCK
  !insertmacro PAP_ACQUIRE_LOCK Startup startup.lock 200 "Another background service startup or update is still in progress. Close Private AI Proxy and retry."
!macroend

!macro PAP_ACQUIRE_INSTANCE_LOCK
  !insertmacro PAP_ACQUIRE_LOCK Instance instance.lock 21 "The Private AI Proxy background service is still running. Install this update from Settings > About."
!macroend

!macro PAP_CHECK_CLI NAME
  SearchPath $R0 "${NAME}"
  ${If} $R0 != ""
    ${StrCase} $R1 "$R0" "L"
    ${StrCase} $R2 "$INSTDIR\${NAME}" "L"
    ${If} $R1 != $R2
      !insertmacro PAP_FAIL "A different ${NAME} executable is already on PATH at $R0. Remove that installation before installing ${PRODUCTNAME}."
    ${EndIf}
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\${NAME}"
    ReadRegStr $R0 SHCTX "${MANUPRODUCTKEY}" ""
    ${StrCase} $R1 "$R0" "L"
    ${StrCase} $R2 "$INSTDIR" "L"
    ${If} $R1 != $R2
      !insertmacro PAP_FAIL "An unrelated ${NAME} executable exists at $INSTDIR\${NAME}. Choose another install directory or remove the conflicting file."
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ${If} $UpdateMode != 1
    !insertmacro PAP_RESOLVE_RESUME_MARKER
    ReadEnvStr $R0 "PAP_INSTALLER_RESUME_MARKER"
    ${If} $R0 != ""
      System::Call 'kernel32::SetEnvironmentVariableW(w "PAP_INSTALLER_RESUME_MARKER", p 0) i.R0'
      ${If} $R0 == 0
        DetailPrint "Could not clear the Private AI Proxy resume marker from the installer environment."
      ${EndIf}
    ${EndIf}
  ${EndIf}
  !insertmacro PAP_ACQUIRE_STARTUP_LOCK
  !insertmacro PAP_CHECK_CLI "private-ai-proxy.exe"
  SearchPath $R0 "pap.exe"
  ${If} $R0 != ""
    !insertmacro PAP_FAIL "A pap.exe executable shadows the pap shortcut at $R0. Remove the conflicting executable before installing ${PRODUCTNAME}."
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\pap.exe"
    !insertmacro PAP_FAIL "A pap.exe executable shadows the pap shortcut in the install directory. Remove the conflicting executable or choose another directory."
  ${EndIf}
  !insertmacro PAP_CHECK_CLI "pap.cmd"
  SearchPath $R0 "aci.exe"
  ${If} $R0 != ""
    !insertmacro PAP_FAIL "An aci.exe executable shadows the aci shortcut at $R0. Remove the conflicting executable before installing ${PRODUCTNAME}."
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\aci.exe"
    !insertmacro PAP_FAIL "An aci.exe executable shadows the aci shortcut in the install directory. Remove the conflicting executable or choose another directory."
  ${EndIf}
  !insertmacro PAP_CHECK_CLI "aci.cmd"
  ${If} $UpdateMode == 1
    ; The desktop updater already requested UpdateRestart. service stop would
    ; restore agents and end the saved session even after the backend exits.
    !insertmacro PAP_ACQUIRE_INSTANCE_LOCK
  ${ElseIf} ${FileExists} "$INSTDIR\private-ai-proxy.exe"
    StrCpy $R4 "$INSTDIR\private-ai-proxy.exe"
    nsExec::ExecToLog '"$R4" service installer-restart --resume-marker "$PapResumeMarker"'
    Pop $R0
    ${If} $R0 != 0
      DetailPrint "Could not preserve the Private AI Proxy background service during upgrade ($R0). Stopping the service."
      Delete "$PapResumeMarker"
      nsExec::ExecToLog '"$R4" --yes service stop'
      Pop $R0
      ${If} $R0 != 0
        !insertmacro PAP_FAIL "The existing Private AI Proxy background service could not be stopped. The installation was not replaced."
      ${EndIf}
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

; sizeof(STARTUPINFOW) depends on the NSIS stub, not the bundled app's architecture.
!if ${NSIS_PTR_SIZE} == 8
  !define PAP_STARTUP_INFO_SIZE 104
!else
  !define PAP_STARTUP_INFO_SIZE 68
!endif

; $R0 is the CLI argument string and $R1 is the timeout in milliseconds.
; Returns 0 or a description of the failure in $R0.
Function PapRunCli
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6
  StrCpy $R6 $R1
  StrCpy $R3 '"$INSTDIR\private-ai-proxy.exe" $R0'

  ; LPTR allocates a zeroed STARTUPINFOW. The other struct is PROCESS_INFORMATION.
  System::Call 'kernel32::LocalAlloc(i 0x40, p ${PAP_STARTUP_INFO_SIZE}) p.R1'
  System::Call '*(p 0, p 0, i 0, i 0) p.R2'
  StrCpy $R0 "could not allocate process state"
  ${If} $R1 != 0
  ${AndIf} $R2 != 0
    System::Call '*$R1(i ${PAP_STARTUP_INFO_SIZE})'
    ; ExecWait uses CREATE_DEFAULT_ERROR_MODE, which allows loader dialogs.
    ; Inherit SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX instead.
    System::Call 'kernel32::GetErrorMode() i.R4'
    IntOp $R5 $R4 | 3
    System::Call 'kernel32::SetErrorMode(i R5)'
    System::Call 'kernel32::CreateProcessW(w "$INSTDIR\private-ai-proxy.exe", w R3, p 0, p 0, i 0, i 0x08000000, p 0, w "$INSTDIR", p R1, p R2) i.R3 ?e'
    Pop $R5
    System::Call 'kernel32::SetErrorMode(i R4)'
    ${If} $R3 == 0
      StrCpy $R0 "could not start (Windows error $R5)"
    ${Else}
      System::Call '*$R2(p .R3, p .R4)'
      System::Call 'kernel32::CloseHandle(p R4)'
      ; Use a wall-clock deadline independent of any output from the CLI.
      System::Call 'kernel32::WaitForSingleObject(p R3, i R6) i.R5'
      ${If} $R5 == 0
        System::Call 'kernel32::GetExitCodeProcess(p R3, *i .R4) i.R5'
        ${If} $R5 == 0
          StrCpy $R0 "could not read its exit code"
        ${ElseIf} $R4 == 0
          StrCpy $R0 0
        ${Else}
          StrCpy $R0 "exit code $R4"
        ${EndIf}
      ${Else}
        StrCpy $R0 "did not finish (wait result $R5)"
        System::Call 'kernel32::TerminateProcess(p R3, i 1) i.R5'
        ${If} $R5 != 0
          System::Call 'kernel32::WaitForSingleObject(p R3, i 5000)'
        ${EndIf}
      ${EndIf}
      System::Call 'kernel32::CloseHandle(p R3)'
    ${EndIf}
  ${EndIf}
  ${If} $R1 != 0
    System::Call 'kernel32::LocalFree(p R1)'
  ${EndIf}
  ${If} $R2 != 0
    System::Free $R2
  ${EndIf}

  Pop $R6
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
FunctionEnd

Function PapResumeBackend
  StrCpy $R0 0
  ${If} $PapResumeMarker != ""
  ${AndIf} ${FileExists} "$PapResumeMarker"
  ${AndIf} ${FileExists} "$INSTDIR\private-ai-proxy.exe"
    Delete "$PapResumeMarker"
    StrCpy $R0 "service start"
    StrCpy $R1 75000
    Call PapRunCli
  ${EndIf}
FunctionEnd

!ifdef MUI_INCLUDED
Function PapResumeAfterFailedInstall
  !insertmacro PAP_RELEASE_LOCKS
  Call PapResumeBackend
  ${If} $R0 != 0
    DetailPrint "Could not resume the Private AI Proxy background service after the failed installation ($R0). Run the installer again and open Private AI Proxy to resume protection."
  ${EndIf}
FunctionEnd

Function .onInstFailed
  Call PapResumeAfterFailedInstall
FunctionEnd
!endif

!macro NSIS_HOOK_POSTINSTALL
  ; WinGet reads the quiet command from Apps & Features, as in electron-builder.
  WriteRegStr SHCTX "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  StrCpy $R0 "cli install"
  StrCpy $R1 30000
  Call PapRunCli
  ${If} $R0 == 0
    ${IfNot} ${FileExists} "$INSTDIR\pap.cmd"
      StrCpy $R0 "the pap shortcut is missing"
    ${ElseIfNot} ${FileExists} "$INSTDIR\aci.cmd"
      StrCpy $R0 "the aci shortcut is missing"
    ${EndIf}
  ${EndIf}
  !insertmacro PAP_RELEASE_LOCKS

  ; Tauri has already installed the app. A CLI warning must allow it to finish and relaunch.
  ${If} $R0 != 0
    DetailPrint "Private AI Proxy was installed, but could not register command-line access ($R0)."
    DetailPrint 'To retry in PowerShell, run: & "$INSTDIR\private-ai-proxy.exe" cli install'
    ${IfNot} ${Silent}
    ${AndIf} $PassiveMode != 1
      SetDetailsView show
    ${EndIf}
    ClearErrors
  ${EndIf}
  Call PapResumeBackend
  ${If} $R0 != 0
    DetailPrint "Private AI Proxy was installed, but could not resume the background service ($R0). Restoring agent settings."
    ${IfNot} ${Silent}
    ${AndIf} $PassiveMode != 1
      SetDetailsView show
    ${EndIf}
    nsExec::ExecToLog '"$INSTDIR\private-ai-proxy.exe" --yes service stop'
    Pop $R0
    ${If} $R0 != 0
      DetailPrint "Could not restore the Private AI Proxy agent settings ($R0). Open Private AI Proxy to resume protection."
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro PAP_ACQUIRE_STARTUP_LOCK
  StrCpy $R4 "$INSTDIR\private-ai-proxy.exe"
  ReadEnvStr $PapResumeMarker "PAP_INSTALLER_RESUME_MARKER"
  ${If} $PapResumeMarker != ""
  ${AndIf} $UpdateMode != 1
  ${AndIf} $DeleteAppDataCheckboxState != 1
  ${AndIf} ${FileExists} "$R4"
    nsExec::ExecToLog '"$R4" service installer-restart --resume-marker "$PapResumeMarker"'
    Pop $R0
    ${If} $R0 != 0
      !insertmacro PAP_FAIL "Private AI Proxy could not prepare the background service for the upgrade."
    ${EndIf}
    StrCpy $UpdateMode 1
  ${EndIf}
  ${If} $UpdateMode == 1
    !insertmacro PAP_ACQUIRE_INSTANCE_LOCK
  ${EndIf}

  ${If} ${FileExists} "$R4"
    ${If} $UpdateMode <> 1
      ExecWait '"$R4" --yes service disable --for-uninstall' $R0
      ${If} $R0 != 0
        !insertmacro PAP_FAIL "Private AI Proxy could not stop starting the background service at login. Uninstall was cancelled."
      ${EndIf}
      ExecWait '"$R4" --yes service stop' $R0
      ${If} $R0 != 0
        !insertmacro PAP_FAIL "The Private AI Proxy background service could not be stopped. Uninstall was cancelled."
      ${EndIf}
      ; Complete uninstall cleanup when agents still point at the Local API.
      ; The reason goes to the uninstall details.
      nsExec::ExecToLog '"$R4" --yes stop --offline --for-uninstall'
      Pop $R0
      ${If} $R0 != 0
        ; The restore can keep failing (a damaged agent config or restore
        ; record, a pending 0.1 import), so it does not block uninstalling;
        ; its data stays unless the user asked to delete it.
        ${If} $DeleteAppDataCheckboxState = 1
          !insertmacro PAP_FAIL "Your coding agents could not be restored: see details. Uninstall was cancelled because deleting the app data would also delete the original agent settings and keys needed to restore them. Fix the problem shown in the details and retry, or uninstall without deleting the app data."
        ${EndIf}
        DetailPrint "Your coding agents could not be restored. The restore data stays in the app data folder; after reinstalling, pap stop --offline --for-uninstall finishes it once the problem above is fixed."
        ${IfNot} ${Silent}
          ${IfNot} ${Cmd} `MessageBox MB_YESNO|MB_ICONEXCLAMATION "Your coding agents could not be restored: see details. Uninstall anyway?$\n$\nThe restore data stays in %APPDATA%, and running pap stop --offline --for-uninstall after reinstalling finishes it once the problem in the details is fixed." IDYES`
            !insertmacro PAP_FAIL "Uninstall was cancelled. Your coding agents were not restored: see details."
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ; Remove the owned alias on upgrades too, before replacing the canonical executable.
    ExecWait '"$R4" --yes cli uninstall' $R0
    ${If} $R0 != 0
      !insertmacro PAP_FAIL "Private AI Proxy could not remove its CLI registration. Uninstall was cancelled."
    ${EndIf}
  ${EndIf}
  ${If} $UpdateMode <> 1
    ; auto-launch uses the app's product name for its per-user Run value.
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ClearErrors
    ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ${IfNot} ${Errors}
      !insertmacro PAP_FAIL "The Private AI Proxy Open at Login entry could not be removed. Uninstall was cancelled."
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro PAP_RELEASE_LOCKS
!macroend
