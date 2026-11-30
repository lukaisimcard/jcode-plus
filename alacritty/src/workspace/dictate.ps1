# jcode+ dictation helper. Spawned by jcode+ (workspace/dictation.rs).
# stdout protocol, one line each, UTF-8:
#   READY <engine>      microphone open, listening
#   PART <text>         live hypothesis for the current phrase
#   FINAL <text>        a finished phrase
#   NOTE <message>      informational (engine fallback)
#   ERR <message>       fatal problem (process exits)
#   DONE                stopped cleanly after a "stop" line on stdin
# Engines: Windows dictation (WinRT, needs Settings > Privacy > Speech > Online speech
# recognition) first, then the offline System.Speech recognizer.
# JCODE_PLUS_DICTATE_ENGINE=sapi forces the offline engine.
# JCODE_PLUS_DICTATE_WAV=<file> feeds a wave file to the offline engine (tests).
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
function Say([string]$tag, [string]$text) {
    $clean = ($text -replace '[\r\n]+', ' ').Trim()
    [Console]::Out.WriteLine("$tag $clean")
    [Console]::Out.Flush()
}

$stdin = [Console]::In
$stopRead = $stdin.ReadLineAsync()
function StopRequested {
    # Wave-file input (tests) runs to the end of the file.
    if ($env:JCODE_PLUS_DICTATE_WAV) { return $false }
    if ($script:stopRead.IsCompleted) {
        $line = $script:stopRead.Result
        if ($null -eq $line -or $line.Trim() -eq 'stop') { return $true }
        $script:stopRead = $script:stdin.ReadLineAsync()
    }
    return $false
}

function Run-WinRT {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    $null = [Windows.Media.SpeechRecognition.SpeechRecognizer, Windows.Media.SpeechRecognition, ContentType = WindowsRuntime]
    $asTaskT = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    } | Select-Object -First 1
    function AwaitOp($op, [Type]$t) {
        $task = $asTaskT.MakeGenericMethod($t).Invoke($null, @($op))
        $task.Wait(-1) | Out-Null
        $task.Result
    }

    $rec = New-Object Windows.Media.SpeechRecognition.SpeechRecognizer
    $rec.Timeouts.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(900)
    $rec.Timeouts.InitialSilenceTimeout = [TimeSpan]::FromSeconds(30)
    $compiled = AwaitOp ($rec.CompileConstraintsAsync()) ([Windows.Media.SpeechRecognition.SpeechRecognitionCompilationResult])
    if ($compiled.Status -ne 'Success') { throw "compile: $($compiled.Status)" }
    $resultType = [Windows.Media.SpeechRecognition.SpeechRecognitionResult]
    $asResult = $asTaskT.MakeGenericMethod($resultType)

    # PowerShell 5 cannot subscribe to WinRT events, so recognize one phrase at a time.
    # Throws (privacy policy not accepted, no mic) before READY, so the caller falls back.
    $op = $rec.RecognizeAsync()
    $task = $asResult.Invoke($null, @($op))
    Say 'READY' 'windows'
    $stopAt = $null
    while ($true) {
        Start-Sleep -Milliseconds 80
        if ($null -eq $stopAt -and (StopRequested)) { $stopAt = [DateTime]::UtcNow }
        if ($task.IsCompleted) {
            if ($task.IsFaulted) { throw $task.Exception.InnerException }
            $r = $task.Result
            if ($r.Text) { Say 'FINAL' $r.Text }
            if ($null -ne $stopAt) { Say 'DONE' ''; return }
            $op = $rec.RecognizeAsync()
            $task = $asResult.Invoke($null, @($op))
        } elseif ($null -ne $stopAt -and ([DateTime]::UtcNow - $stopAt).TotalMilliseconds -gt 2500) {
            # Let the phrase being spoken finish, then give up on it.
            try { $op.Cancel() } catch {}
            Say 'DONE' ''
            return
        }
    }
}

function Run-Sapi {
    Add-Type -AssemblyName System.Speech
    $eng = New-Object System.Speech.Recognition.SpeechRecognitionEngine
    $eng.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
    $wav = $env:JCODE_PLUS_DICTATE_WAV
    if ($wav) { $eng.SetInputToWaveFile($wav) } else { $eng.SetInputToDefaultAudioDevice() }
    $eng.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(700)
    $null = Register-ObjectEvent -InputObject $eng -EventName SpeechHypothesized -SourceIdentifier jp.hyp
    $null = Register-ObjectEvent -InputObject $eng -EventName SpeechRecognized -SourceIdentifier jp.res
    $null = Register-ObjectEvent -InputObject $eng -EventName RecognizeCompleted -SourceIdentifier jp.done
    $eng.RecognizeAsync([System.Speech.Recognition.RecognizeMode]::Multiple)
    Say 'READY' 'offline'
    $stopping = $false
    while ($true) {
        $ev = Wait-Event -Timeout 0.1
        if ($ev) {
            $id = $ev.SourceIdentifier
            $a = $ev.SourceEventArgs
            Remove-Event -EventIdentifier $ev.EventIdentifier
            switch ($id) {
                'jp.hyp' { Say 'PART' $a.Result.Text }
                'jp.res' { if ($a.Result.Text) { Say 'FINAL' $a.Result.Text } }
                'jp.done' { Say 'DONE' ''; return }
            }
        }
        if (-not $stopping -and (StopRequested)) {
            $stopping = $true
            $eng.RecognizeAsyncStop()
        }
    }
}

try {
    $useSapi = $env:JCODE_PLUS_DICTATE_ENGINE -eq 'sapi' -or $env:JCODE_PLUS_DICTATE_WAV
    if (-not $useSapi) {
        try { Run-WinRT; exit 0 }
        catch {
            $msg = $_.Exception.Message
            if ($msg -match 'privacy') {
                Say 'NOTE' 'Offline engine. For better accuracy turn on Settings > Privacy > Speech > Online speech recognition'
            } else {
                Say 'NOTE' "Windows dictation unavailable, using offline engine: $msg"
            }
        }
    }
    Run-Sapi
} catch {
    Say 'ERR' $_.Exception.Message
    exit 1
}
