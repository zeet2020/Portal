; Other machines must be able to reach Portal: TCP and UDP on a port that
; changes, and mDNS on UDP 5353. One rule for the program covers them all.
; Not on public networks.
!macro NSIS_HOOK_POSTINSTALL
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Portal"'
  nsExec::Exec 'netsh advfirewall firewall add rule name="Portal" dir=in action=allow program="$INSTDIR\portal.exe" enable=yes profile=private,domain'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Portal"'
!macroend
