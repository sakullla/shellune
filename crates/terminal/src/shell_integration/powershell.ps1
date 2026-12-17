# Shellune shell integration for Windows PowerShell 5.1 and PowerShell 7.
#
# Passed inline with -NoExit -EncodedCommand, never as a file, so no execution
# policy applies. The user's $PROFILE has already run when this runs; their prompt
# function is wrapped, not replaced, and its output is kept.
# Comment lines and indentation are removed before encoding (the encoded command has
# to stay short), so no line may continue a string across a line break.
if (-not (Test-Path Variable:Global:__ShelluneOn)) {
$Global:__ShelluneOn = $true
$Global:__ShelluneRan = $false
$Global:__ShelluneFirst = $true
$Global:__ShelluneHooked = $false
$Global:__ShelluneCode = $Global:LASTEXITCODE
$Global:__ShelluneHist = (Get-History -Count 1).Id
$Global:__ShelluneUser = $function:prompt
function Global:__ShelluneEsc([string]$s) {
  $s.Replace('\', '\\').Replace(';', '\x3b').Replace("`n", '\x0a').Replace("`r", '\x0d').Replace([string][char]27, '\x1b').Replace([string][char]7, '\x07')
}
# With PSReadLine the line is known the moment it is accepted: E and C go out
# before the command runs. Hooked lazily, because PSReadLine may load late.
function Global:__ShelluneHook {
  if (-not $Global:__ShelluneHooked -and (Test-Path Function:\PSConsoleHostReadLine)) {
    $Global:__ShelluneHooked = $true
    $Global:__ShelluneRead = $function:PSConsoleHostReadLine
    function Global:PSConsoleHostReadLine {
      $l = & $Global:__ShelluneRead
      if ("$l".Trim()) {
        $Global:__ShelluneRan = $true
        [Console]::Write("$([char]27)]633;E;$(__ShelluneEsc $l)$([char]7)$([char]27)]133;C$([char]7)")
      }
      $l
    }
  }
}
function Global:prompt {
  $ok = $Global:?
  $code = $Global:LASTEXITCODE
  $e = [char]27
  $b = [char]7
  $r = ''
  $h = Get-History -Count 1
  # PowerShell 7 adds this script itself to the history once it has run, so the
  # first prompt only records the baseline and never reports a block.
  $new = $h -and $h.Id -ne $Global:__ShelluneHist -and -not $Global:__ShelluneFirst
  $Global:__ShelluneFirst = $false
  if ($Global:__ShelluneRan -or (-not $Global:__ShelluneHooked -and $new)) {
    if (-not $Global:__ShelluneHooked) { $r += "$e]633;E;$(__ShelluneEsc $h.CommandLine)$b" }
    $x = 1
    if ($ok) { $x = 0 } elseif ($code -is [int] -and $code -ne 0 -and $code -ne $Global:__ShelluneCode) { $x = $code }
    $r += "$e]133;D;$x$b"
  }
  if ($h) { $Global:__ShelluneHist = $h.Id }
  $Global:__ShelluneRan = $false
  $Global:__ShelluneCode = $code
  $loc = $ExecutionContext.SessionState.Path.CurrentLocation
  if ($loc.Provider.Name -eq 'FileSystem') {
    $p = $loc.ProviderPath.Replace('\', '/').Replace('%', '%25')
    if (-not $p.StartsWith('/')) { $p = '/' + $p }
    $r += "$e]7;file://$([Environment]::MachineName)$p$b"
  }
  [Console]::Write("$r$e]133;A$b")
  __ShelluneHook
  $u = & $Global:__ShelluneUser
  if ($null -ne $code) { $Global:LASTEXITCODE = $code }
  "$u$e]133;B$b"
}
}
