; Uninstalling PAW also removes the system component (the Windows service).
; ASCII only on purpose: makensis reads an included file without a BOM in the system code page.
;
; When:
;   - a real uninstall (Control Panel / Settings > Apps) copies the uninstaller to a temp dir first,
;     so $EXEDIR differs from $INSTDIR;
;   - NOT during an upgrade: the new installer runs the old uninstaller in place with `_?=`
;     ($EXEDIR equals $INSTDIR), and the built-in updater adds /UPDATE ($UpdateMode = 1). A service that
;     no longer matches the new version is repaired the next time TUN is turned on;
;   - nothing at all (no UAC) when the service is not registered.
; How: the NSIS install is per-user, so the uninstaller is not elevated - run the bundled
; jiojiopaw-svc-uninstall.exe with "runas" (one UAC; stops and deletes the service and
; %ProgramData%\JioJioPAW). Declining the UAC keeps the service and the uninstall carries on.

!macro NSIS_HOOK_PREUNINSTALL
  Push $0
  Push $1
  ${If} $UpdateMode <> 1
  ${AndIf} "$EXEDIR" != "$INSTDIR"
    nsExec::ExecToStack '"$SYSDIR\sc.exe" query jiojiopaw-service'
    Pop $0 ; exit code: 0 = registered, 1060 = not registered, "error" = sc did not run
    Pop $1 ; output (unused)
    ${If} $0 == "0"
    ${AndIf} ${FileExists} "$INSTDIR\service\jiojiopaw-svc-uninstall.exe"
      ; Close a running PAW first: removing the service while it hosts the core drops the user's network.
      !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
      ExecShellWait "runas" "$INSTDIR\service\jiojiopaw-svc-uninstall.exe" "" SW_HIDE
    ${EndIf}
  ${EndIf}
  Pop $1
  Pop $0
!macroend
