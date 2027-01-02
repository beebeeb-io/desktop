; Deletes a folder of app data, but never the copies of a person's own files the app put there. Each can be the only
; one left of what it holds:
;   "Changes not sent"      changes that never reached Beebeeb: kept at a sign-out (%APPDATA%\beebeeb), or when the
;                           person kept the other version of a file (%LOCALAPPDATA%\<identifier>)
;   "Replaced on this PC"   this PC's version of a file that Beebeeb's version replaced (%LOCALAPPDATA%\<identifier>)
; The names are the engine's (sign_out/kept_names.rs, app/conflicts_api.rs); a test there fails when they differ.
;
;   Push "<folder>"
;   Call un.BbDeleteExceptCopies
;
; Everything else in the folder goes, and the folder too once it is empty. An empty copies folder goes as well. A folder
; one level down that holds copies is left whole: name it in a call of its own first (the test build's state folder).
; Tested on made-up folders by keep-copies.tests.ps1.

!define BB_COPIES_NOT_SENT "Changes not sent"
!define BB_COPIES_REPLACED "Replaced on this PC"

; `un`: "un." for the uninstaller, "" for the test's little installer.
!macro BB_DELETE_EXCEPT_COPIES un
Function ${un}BbDeleteExceptCopies
  Exch $0 ; the folder
  Push $1 ; the search
  Push $2 ; one name in the folder
  FindFirst $1 $2 "$0\*"
  bb_next:
    StrCmp $2 "" bb_done
    StrCmp $2 "." bb_step
    StrCmp $2 ".." bb_step
    StrCmp $2 "${BB_COPIES_NOT_SENT}" bb_step
    StrCmp $2 "${BB_COPIES_REPLACED}" bb_step
    IfFileExists "$0\$2\${BB_COPIES_NOT_SENT}\*.*" bb_step
    IfFileExists "$0\$2\${BB_COPIES_REPLACED}\*.*" bb_step
    IfFileExists "$0\$2\*.*" 0 bb_file
      RMDir /r "$0\$2"
      Goto bb_step
    bb_file:
      Delete "$0\$2"
  bb_step:
    FindNext $1 $2
    Goto bb_next
  bb_done:
  FindClose $1
  ; Without /r: only an empty folder goes.
  RMDir "$0\${BB_COPIES_NOT_SENT}"
  RMDir "$0\${BB_COPIES_REPLACED}"
  RMDir "$0"
  Pop $2
  Pop $1
  Pop $0
FunctionEnd
!macroend

; Adds `folder` on a line of its own to `list` when it is there.
!macro BB_LIST_IF_THERE list folder
  ${If} ${FileExists} "${folder}\*.*"
    StrCpy ${list} "${list}$\n${folder}"
  ${EndIf}
!macroend
