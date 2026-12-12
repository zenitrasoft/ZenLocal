; Both hooks only act on a real uninstall. Updates pass /UPDATE, and a manual
; upgrade runs the old uninstaller in place ($EXEDIR == $INSTDIR), while a real
; uninstall runs it from a temp copy.

; Removing the ZenLocal CA from the user's Root store makes Windows show a
; prompt. By the time "Also delete C:\ZenLocal" is handled, the app and servers
; are closed, so no database files are held open.
; RMDir /r walks into junctions and symlinks, so a project linked into www from
; D:\code would be deleted at its real location. rd /s only removes the link.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIf} $EXEDIR != $INSTDIR
    nsExec::Exec '"$SYSDIR\certutil.exe" -user -delstore Root "ZenLocal Development CA"'
    Pop $0
    ${If} $DeleteAppDataCheckboxState = 1
      nsExec::Exec '"$SYSDIR\cmd.exe" /c rd /s /q "C:\ZenLocal"'
      Pop $0
    ${EndIf}
  ${EndIf}
!macroend

; --uninstall reverts PATH and NODE_EXTRA_CA_CERTS, and --everything also
; removes the hosts file lines. This has to run before the app's files are
; deleted.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIf} $EXEDIR != $INSTDIR
    ${If} $DeleteAppDataCheckboxState = 1
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall --everything'
    ${Else}
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall'
    ${EndIf}
  ${EndIf}
!macroend

; Apache and PHP need the Visual C++ runtime, which isn't part of Windows, and
; one at least as new as the MSVC that built them. fetch-stack.mjs fails when the
; stack needs a newer one than this. The redistributable installs machine-wide
; and asks for UAC, so it only runs when the runtime is missing or older.
!define VC_RUNTIME_MINOR 52
!macro NSIS_HOOK_POSTINSTALL
  ReadRegDWORD $0 HKLM64 "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Installed"
  ReadRegDWORD $1 HKLM64 "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Minor"
  ${If} $0 <> 1
  ${OrIf} $1 < ${VC_RUNTIME_MINOR}
    DetailPrint "Installing the Microsoft Visual C++ Redistributable..."
    nsExec::ExecToLog '"$SYSDIR\curl.exe" -fsSL --retry 2 -o "$TEMP\vc_redist.x64.exe" https://aka.ms/vc14/vc_redist.x64.exe'
    Pop $0
    ${If} $0 = 0
      ExecWait '"$TEMP\vc_redist.x64.exe" /install /quiet /norestart'
    ${EndIf}
    Delete "$TEMP\vc_redist.x64.exe"
  ${EndIf}
!macroend
