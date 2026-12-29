; Other machines must be able to reach Portal: TCP and UDP on a port that
; changes, and mDNS on UDP 5353. One rule for the program covers them all.
; From the local network only, and not on public ones.
; The lock screen service runs portal.exe, which can't be replaced meanwhile.
; It is there only if it was switched on in Settings; otherwise these do nothing.
!macro NSIS_HOOK_PREINSTALL
  nsExec::Exec 'net stop PortalInput'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::Exec 'net start PortalInput'
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Portal"'
  nsExec::Exec 'netsh advfirewall firewall add rule name="Portal" dir=in action=allow program="$INSTDIR\portal.exe" enable=yes profile=private,domain remoteip=localsubnet'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'net stop PortalInput'
  nsExec::Exec 'sc delete PortalInput'
  Delete "$INSTDIR\service.log"
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Portal"'
!macroend
