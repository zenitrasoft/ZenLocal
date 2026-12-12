; Both hooks only act on a real uninstall. Updates pass /UPDATE, and a manual
; upgrade runs the old uninstaller in place ($EXEDIR == $INSTDIR), while a real
; uninstall runs it from a temp copy.

; Removing the ZenLocal CA from the user's Root store makes Windows show a
; prompt. By the time "Also delete C:\ZenLocal" is handled, the app and servers
; are closed, so no database files are held open. The stack junction (used for
; a non-ASCII install path) is removed first so that RMDir /r can't follow it.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIf} $EXEDIR != $INSTDIR
    nsExec::Exec '"$SYSDIR\certutil.exe" -user -delstore Root "ZenLocal Development CA"'
    Pop $0
    ${If} $DeleteAppDataCheckboxState = 1
      RMDir "C:\ZenLocal\stack"
      RMDir /r "C:\ZenLocal"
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
