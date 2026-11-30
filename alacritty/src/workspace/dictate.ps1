# jcode+ dictation helper. Spawned by jcode+ (workspace/dictation.rs).
# stdout protocol, one line each, UTF-8:
#   READY <engine>      microphone open, listening
#   PART <text>         live hypothesis for the current phrase
#   FINAL <text>        a finished phrase
#   LEVEL <0-100>       microphone input peak (about 8 per second)
#   NOTE <message>      informational (engine fallback, recognizer status)
#   ERR <message>       fatal problem (process exits)
#   DONE                stopped cleanly after a "stop" line on stdin
#   DEV <id>\t<name>    (list mode only) one capture device; <id> "*" marks the default
# Engines: Windows dictation (WinRT, needs Settings > Privacy > Speech > Online speech
# recognition) first, then the offline System.Speech recognizer.
# Settings (environment, all optional):
#   JCODE_PLUS_DICTATE_ENGINE=auto|windows|sapi   engine choice (default auto)
#   JCODE_PLUS_DICTATE_LANG=en-GB                 recognizer language (default: system)
#   JCODE_PLUS_DICTATE_PAUSE_MS=900               silence that ends a phrase
#   JCODE_PLUS_DICTATE_MIC=<endpoint id>          microphone; made the Windows default input
#                                                 while dictating, restored afterwards
#   JCODE_PLUS_DICTATE_LIST=1                     print DEV lines and exit
#   JCODE_PLUS_DICTATE_WAV=<file>                 feed a wave file to the offline engine (tests)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
function Say([string]$tag, [string]$text) {
    $clean = ($text -replace '[\r\n]+', ' ').Trim()
    [Console]::Out.WriteLine("$tag $clean")
    [Console]::Out.Flush()
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace JcodePlus {
    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator {
        int EnumAudioEndpoints(int dataFlow, int stateMask, out IntPtr devices);
        int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice endpoint);
        int GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IMMDevice device);
    }
    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice {
        int Activate(ref Guid iid, int clsCtx, IntPtr activationParams, [MarshalAs(UnmanagedType.IUnknown)] out object iface);
        int OpenPropertyStore(int access, out IntPtr props);
        int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
        int GetState(out int state);
    }
    [ComImport, Guid("C02216F6-8C67-4B5B-9D00-D008E73E0064"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioMeterInformation { int GetPeakValue(out float peak); }
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumeratorCom {}
    // Undocumented but stable since Vista (used by the Sound control panel itself).
    [ComImport, Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IPolicyConfig {
        int GetMixFormat(IntPtr a, IntPtr b);
        int GetDeviceFormat(IntPtr a, int b, IntPtr c);
        int ResetDeviceFormat(IntPtr a);
        int SetDeviceFormat(IntPtr a, IntPtr b, IntPtr c);
        int GetProcessingPeriod(IntPtr a, int b, IntPtr c, IntPtr d);
        int SetProcessingPeriod(IntPtr a, IntPtr b);
        int GetShareMode(IntPtr a, IntPtr b);
        int SetShareMode(IntPtr a, IntPtr b);
        int GetPropertyValue(IntPtr a, IntPtr b, IntPtr c);
        int SetPropertyValue(IntPtr a, IntPtr b, IntPtr c);
        int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
        int SetEndpointVisibility(IntPtr a, int b);
    }
    [ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")] class PolicyConfigClient {}

    /// Watches stdin for "stop" on a background thread. Console.In.ReadLineAsync is
    /// synchronous on .NET Framework, which would block until the user stops dictating.
    public static class StopWatch {
        static volatile bool stop;
        public static bool Requested { get { return stop; } }
        public static void Start() {
            var t = new System.Threading.Thread(() => {
                try {
                    while (true) {
                        string line = Console.In.ReadLine();
                        if (line == null || line.Trim() == "stop") { stop = true; return; }
                    }
                } catch { stop = true; }
            });
            t.IsBackground = true;
            t.Start();
        }
    }

    public class Meter {
        IAudioMeterInformation m;
        internal Meter(IAudioMeterInformation m) { this.m = m; }
        public int Percent() { float p; return m.GetPeakValue(out p) == 0 ? (int)Math.Round(Math.Min(1f, Math.Max(0f, p)) * 100f) : -1; }
    }

    public static class Mic {
        static IMMDeviceEnumerator En() { return (IMMDeviceEnumerator)new MMDeviceEnumeratorCom(); }
        /// Default capture endpoint id ("{0.0.1.00000000}.{guid}") or null.
        public static string DefaultId() {
            IMMDevice d;
            if (En().GetDefaultAudioEndpoint(1, 0, out d) != 0 || d == null) return null;
            string id; d.GetId(out id); return id;
        }
        /// Make `id` the default capture device for every role.
        public static void SetDefault(string id) {
            var p = (IPolicyConfig)new PolicyConfigClient();
            for (int role = 0; role < 3; role++) Marshal.ThrowExceptionForHR(p.SetDefaultEndpoint(id, role));
        }
        public static Meter Open(string id) {
            IMMDevice d;
            if (En().GetDevice(id, out d) != 0 || d == null) return null;
            Guid iid = typeof(IAudioMeterInformation).GUID;
            object o;
            if (d.Activate(ref iid, 23, IntPtr.Zero, out o) != 0 || o == null) return null;
            return new Meter((IAudioMeterInformation)o);
        }
    }
}
'@

$stateDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$restoreFile = Join-Path $stateDir 'mic-restore.txt'
# Written when Windows dictation answers Unknown, so Auto goes straight to offline for a while.
$winrtBrokenFile = Join-Path $stateDir 'winrt-dictation-broken.txt'

# A previous run that was killed before restoring the default microphone.
if (Test-Path $restoreFile) {
    try { [JcodePlus.Mic]::SetDefault((Get-Content $restoreFile -Raw).Trim()) } catch {}
    Remove-Item $restoreFile -ErrorAction SilentlyContinue
}

function Await-Op($op, [Type]$t) {
    $m = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    } | Select-Object -First 1
    $task = $m.MakeGenericMethod($t).Invoke($null, @($op))
    $task.Wait(-1) | Out-Null
    $task.Result
}

function List-Devices {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    $null = [Windows.Devices.Enumeration.DeviceInformation, Windows.Devices.Enumeration, ContentType = WindowsRuntime]
    $null = [Windows.Media.Devices.MediaDevice, Windows.Media.Devices, ContentType = WindowsRuntime]
    $sel = [Windows.Media.Devices.MediaDevice]::GetAudioCaptureSelector()
    $all = Await-Op ([Windows.Devices.Enumeration.DeviceInformation]::FindAllAsync($sel)) ([Windows.Devices.Enumeration.DeviceInformationCollection])
    $def = [JcodePlus.Mic]::DefaultId()
    foreach ($d in $all) {
        if (-not $d.IsEnabled) { continue }
        # WinRT id: \\?\SWD#MMDEVAPI#{0.0.1.00000000}.{guid}#{interface}; keep the MMDevice part.
        if ($d.Id -match '(\{0\.0\.1\.[0-9a-fA-F]+\}\.\{[0-9a-fA-F-]+\})') {
            $id = $Matches[1]
            $mark = if ($id -eq $def) { '*' } else { '' }
            [Console]::Out.WriteLine("DEV $mark$id`t$($d.Name)")
        }
    }
    [Console]::Out.Flush()
}

function StopRequested {
    # Wave-file input (tests) runs to the end of the file.
    if ($env:JCODE_PLUS_DICTATE_WAV) { return $false }
    return [JcodePlus.StopWatch]::Requested
}

$pauseMs = 900
if ($env:JCODE_PLUS_DICTATE_PAUSE_MS -match '^\d+$') { $pauseMs = [Math]::Min(5000, [Math]::Max(300, [int]$env:JCODE_PLUS_DICTATE_PAUSE_MS)) }
$lang = "$env:JCODE_PLUS_DICTATE_LANG".Trim()

# Input level meter on the active microphone (shown in the pill, explains silent mics).
$meter = $null
$lastLevelAt = [DateTime]::MinValue
$levelPeak = 0
function Pump-Level {
    if ($null -eq $script:meter) { return }
    $p = $script:meter.Percent()
    if ($p -gt $script:levelPeak) { $script:levelPeak = $p }
    if (([DateTime]::UtcNow - $script:lastLevelAt).TotalMilliseconds -ge 120) {
        Say 'LEVEL' ([string]$script:levelPeak)
        $script:levelPeak = 0
        $script:lastLevelAt = [DateTime]::UtcNow
    }
}

function Run-WinRT {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    $null = [Windows.Media.SpeechRecognition.SpeechRecognizer, Windows.Media.SpeechRecognition, ContentType = WindowsRuntime]
    $null = [Windows.Globalization.Language, Windows.Globalization, ContentType = WindowsRuntime]
    $asTaskT = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    } | Select-Object -First 1

    $rec = $null
    if ($lang) {
        $supported = @([Windows.Media.SpeechRecognition.SpeechRecognizer]::SupportedTopicLanguages | ForEach-Object { $_.LanguageTag })
        $match = $supported | Where-Object { $_ -ieq $lang } | Select-Object -First 1
        if ($match) {
            $rec = New-Object Windows.Media.SpeechRecognition.SpeechRecognizer((New-Object Windows.Globalization.Language($match)))
        } else {
            Say 'NOTE' "Language $lang is not installed for Windows dictation, using the system language"
        }
    }
    if ($null -eq $rec) { $rec = New-Object Windows.Media.SpeechRecognition.SpeechRecognizer }
    $rec.Timeouts.EndSilenceTimeout = [TimeSpan]::FromMilliseconds($pauseMs)
    $rec.Timeouts.InitialSilenceTimeout = [TimeSpan]::FromSeconds(30)
    $compiled = Await-Op ($rec.CompileConstraintsAsync()) ([Windows.Media.SpeechRecognition.SpeechRecognitionCompilationResult])
    if ($compiled.Status -ne 'Success') { throw "compile: $($compiled.Status)" }
    $asResult = $asTaskT.MakeGenericMethod([Windows.Media.SpeechRecognition.SpeechRecognitionResult])

    # PowerShell 5 cannot subscribe to WinRT events, so recognize one phrase at a time.
    # Throws (privacy policy not accepted, no mic) before READY, so the caller falls back.
    $op = $rec.RecognizeAsync()
    $task = $asResult.Invoke($null, @($op))
    Say 'READY' 'windows'
    $stopAt = $null
    $worked = $false
    while ($true) {
        Start-Sleep -Milliseconds 60
        Pump-Level
        if ($null -eq $stopAt -and (StopRequested)) { $stopAt = [DateTime]::UtcNow }
        if ($task.IsCompleted) {
            if ($task.IsFaulted) { throw $task.Exception.InnerException }
            $r = $task.Result
            # Some Windows builds return Unknown with no text for every dictation attempt
            # (an OS recognizer fault, also seen in packaged apps). Remember it and fall back.
            if (-not $worked -and -not $r.Text -and "$($r.Status)" -eq 'Unknown') {
                try { Set-Content -Path $winrtBrokenFile -Value ([DateTime]::UtcNow.ToString('o')) -Encoding ASCII } catch {}
                throw 'Windows dictation is not working on this PC (result status Unknown)'
            }
            if ($r.Text) { Say 'FINAL' $r.Text }
            switch ("$($r.Status)") {
                'Success' {
                    $worked = $true
                    Remove-Item $winrtBrokenFile -ErrorAction SilentlyContinue
                }
                'TimeoutExceeded' {}
                'UserCanceled' {}
                'AudioQualityFailure' { Say 'NOTE' 'Audio too quiet or noisy. Check the microphone in Settings > Voice' }
                'MicrophoneUnavailable' { throw 'the microphone is unavailable (in use, unplugged or blocked in Privacy > Microphone)' }
                'NetworkFailure' { Say 'NOTE' 'Windows dictation needs a network connection' }
                default { Say 'NOTE' "Windows dictation: $($r.Status)" }
            }
            if ($null -ne $stopAt) { Say 'DONE' ''; return }
            $op = $rec.RecognizeAsync()
            $task = $asResult.Invoke($null, @($op))
        } elseif ($null -ne $stopAt -and ([DateTime]::UtcNow - $stopAt).TotalMilliseconds -gt (2000 + $pauseMs)) {
            # Let the phrase being spoken finish, then give up on it.
            try { $op.Cancel() } catch {}
            Say 'DONE' ''
            return
        }
    }
}

# Local Whisper (whisper.cpp): record the microphone to a WAV with MCI while the user talks,
# then transcribe it on stop. Binary and model are downloaded once into <data>\whisper.
$whisperDir = Join-Path $stateDir 'whisper'
$whisperBinUrl = 'https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip'
$whisperModel = 'ggml-small.en-q5_1.bin'
$whisperModelUrl = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$whisperModel"
# Coding vocabulary so names and tools are spelled the way they are typed.
$whisperPrompt = 'jcode, Rust, cargo, Git, GitHub, PowerShell, refactor, TypeScript, Python, npm, README, JSON, API.'

Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text;
namespace JcodePlus {
    public static class Mci {
        [DllImport("winmm.dll", CharSet = CharSet.Unicode)] static extern int mciSendStringW(string cmd, StringBuilder ret, int len, IntPtr cb);
        [DllImport("winmm.dll", CharSet = CharSet.Unicode)] static extern bool mciGetErrorStringW(int err, StringBuilder buf, int len);
        public static string Send(string cmd) {
            var sb = new StringBuilder(256);
            int e = mciSendStringW(cmd, sb, 256, IntPtr.Zero);
            if (e != 0) { var eb = new StringBuilder(256); mciGetErrorStringW(e, eb, 256); throw new Exception("recording failed: " + eb.ToString()); }
            return sb.ToString();
        }
    }
}
'@

function Whisper-Cli { Join-Path $whisperDir 'bin\Release\whisper-cli.exe' }
function Whisper-ModelPath { Join-Path $whisperDir $whisperModel }

# Start downloading whatever is missing. Returns a list of pending downloads.
function Start-WhisperDownloads {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    New-Item -ItemType Directory -Force $whisperDir | Out-Null
    $jobs = @()
    if (-not (Test-Path (Whisper-Cli))) {
        $zip = Join-Path $whisperDir 'whisper-bin-x64.zip'
        $wc = New-Object System.Net.WebClient
        $jobs += [pscustomobject]@{ Name = 'speech engine'; Tmp = "$zip.part"; Final = $zip; Size = 9100000; Task = $wc.DownloadFileTaskAsync($whisperBinUrl, "$zip.part"); Zip = $true }
    }
    if (-not (Test-Path (Whisper-ModelPath))) {
        $m = Whisper-ModelPath
        $wc = New-Object System.Net.WebClient
        $jobs += [pscustomobject]@{ Name = 'speech model'; Tmp = "$m.part"; Final = $m; Size = 190098681; Task = $wc.DownloadFileTaskAsync($whisperModelUrl, "$m.part"); Zip = $false }
    }
    return ,$jobs
}

# One progress line for running downloads; finishes completed ones. $true when all done.
$script:lastDlNote = [DateTime]::MinValue
function Pump-Downloads($jobs) {
    $done = $true
    $have = 0; $total = 0
    foreach ($j in $jobs) {
        $total += $j.Size
        if ($j.Task.IsFaulted) { throw "could not download the $($j.Name): $($j.Task.Exception.InnerException.Message)" }
        if ($j.Task.IsCompleted) {
            if (Test-Path $j.Tmp) {
                Move-Item -Force $j.Tmp $j.Final
                if ($j.Zip) {
                    Expand-Archive -Force $j.Final (Join-Path $whisperDir 'bin')
                    Remove-Item $j.Final -ErrorAction SilentlyContinue
                }
            }
            $have += $j.Size
        } else {
            $done = $false
            if (Test-Path $j.Tmp) { $have += (Get-Item $j.Tmp).Length }
        }
    }
    if (-not $done -and ([DateTime]::UtcNow - $script:lastDlNote).TotalMilliseconds -ge 700) {
        $pct = [int](100 * $have / [Math]::Max(1, $total))
        Say 'NOTE' ("Downloading Whisper (first time only, {0} MB) {1}%" -f [int]($total / 1MB), $pct)
        $script:lastDlNote = [DateTime]::UtcNow
    }
    return $done
}

function Run-Whisper {
    $jobs = Start-WhisperDownloads
    $wav = $env:JCODE_PLUS_DICTATE_WAV
    $recorded = $null
    if (-not $wav) {
        $recorded = Join-Path $stateDir 'dictation.wav'
        Remove-Item $recorded -ErrorAction SilentlyContinue
        try { [JcodePlus.Mci]::Send('close jprec') | Out-Null } catch {}
        [JcodePlus.Mci]::Send('open new type waveaudio alias jprec') | Out-Null
        [JcodePlus.Mci]::Send('set jprec bitspersample 16 channels 1 samplespersec 16000 bytespersec 32000 alignment 2') | Out-Null
        [JcodePlus.Mci]::Send('record jprec') | Out-Null
        Say 'READY' 'whisper'
        try {
            while (-not (StopRequested)) {
                Start-Sleep -Milliseconds 60
                Pump-Level
                if ($jobs.Count) { $null = Pump-Downloads $jobs }
            }
            [JcodePlus.Mci]::Send('stop jprec') | Out-Null
            [JcodePlus.Mci]::Send("save jprec `"$recorded`"") | Out-Null
        } finally {
            try { [JcodePlus.Mci]::Send('close jprec') | Out-Null } catch {}
        }
        $wav = $recorded
    } else {
        Say 'READY' 'whisper'
    }
    while ($jobs.Count -and -not (Pump-Downloads $jobs)) { Start-Sleep -Milliseconds 200 }
    if ($jobs.Count) { $null = Pump-Downloads $jobs }

    Say 'NOTE' 'Transcribing'
    $threads = [Math]::Max(2, [Math]::Min(8, [Environment]::ProcessorCount))
    $outBase = Join-Path $stateDir 'dictation-out'
    Remove-Item "$outBase.txt" -ErrorAction SilentlyContinue
    $wargs = @('-m', (Whisper-ModelPath), '-f', $wav, '-l', 'en', '-t', "$threads", '-nt', '-np', '-otxt', '-of', $outBase, '--prompt', $whisperPrompt)
    $quoted = ($wargs | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }) -join ' '
    $p = Start-Process -FilePath (Whisper-Cli) -ArgumentList $quoted -WindowStyle Hidden -PassThru
    $started = [DateTime]::UtcNow
    while (-not $p.HasExited) {
        Start-Sleep -Milliseconds 250
        $secs = [int]([DateTime]::UtcNow - $started).TotalSeconds
        Say 'NOTE' "Transcribing ${secs}s"
    }
    if (-not (Test-Path "$outBase.txt")) { throw "Whisper failed (exit code $($p.ExitCode))" }
    $text = (Get-Content "$outBase.txt" -Raw -Encoding UTF8)
    # Drop non-speech tags such as [BLANK_AUDIO], (music), [typing].
    $text = ($text -replace '\[[^\]]*\]', ' ' -replace '\([^\)]*\)', ' ' -replace '\s+', ' ').Trim()
    if ($text) { Say 'FINAL' $text }
    if ($recorded) { Remove-Item $recorded -ErrorAction SilentlyContinue }
    Remove-Item "$outBase.txt" -ErrorAction SilentlyContinue
    Say 'DONE' ''
}

function Run-Sapi {
    Add-Type -AssemblyName System.Speech
    $eng = $null
    if ($lang) {
        $info = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers() |
            Where-Object { $_.Culture.Name -ieq $lang } | Select-Object -First 1
        if ($info) { $eng = New-Object System.Speech.Recognition.SpeechRecognitionEngine($info) }
        else { Say 'NOTE' "Offline language $lang is not installed, using the default" }
    }
    if ($null -eq $eng) { $eng = New-Object System.Speech.Recognition.SpeechRecognitionEngine }
    $eng.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
    $wav = $env:JCODE_PLUS_DICTATE_WAV
    if ($wav) { $eng.SetInputToWaveFile($wav) } else { $eng.SetInputToDefaultAudioDevice() }
    $eng.EndSilenceTimeout = [TimeSpan]::FromMilliseconds($pauseMs)
    $null = Register-ObjectEvent -InputObject $eng -EventName SpeechHypothesized -SourceIdentifier jp.hyp
    $null = Register-ObjectEvent -InputObject $eng -EventName SpeechRecognized -SourceIdentifier jp.res
    $null = Register-ObjectEvent -InputObject $eng -EventName SpeechRecognitionRejected -SourceIdentifier jp.rej
    $null = Register-ObjectEvent -InputObject $eng -EventName RecognizeCompleted -SourceIdentifier jp.done
    $eng.RecognizeAsync([System.Speech.Recognition.RecognizeMode]::Multiple)
    Say 'READY' 'offline'
    $stopping = $false
    while ($true) {
        $ev = Wait-Event -Timeout 0.06
        if ($ev) {
            $id = $ev.SourceIdentifier
            $a = $ev.SourceEventArgs
            Remove-Event -EventIdentifier $ev.EventIdentifier
            switch ($id) {
                'jp.hyp' { Say 'PART' $a.Result.Text }
                'jp.res' { if ($a.Result.Text) { Say 'FINAL' $a.Result.Text } }
                # Low confidence: keep it as the live hypothesis so it is not silently lost.
                'jp.rej' { if ($a.Result -and $a.Result.Text) { Say 'PART' $a.Result.Text } }
                'jp.done' { Say 'DONE' ''; return }
            }
        }
        if (-not $wav) { Pump-Level }
        if (-not $stopping -and (StopRequested)) {
            $stopping = $true
            $eng.RecognizeAsyncStop()
        }
    }
}

if ($env:JCODE_PLUS_DICTATE_LIST) {
    try { List-Devices; exit 0 } catch { Say 'ERR' $_.Exception.Message; exit 1 }
}

[JcodePlus.StopWatch]::Start()
$previousMic = $null
try {
    $wantMic = "$env:JCODE_PLUS_DICTATE_MIC".Trim()
    if ($wantMic -and -not $env:JCODE_PLUS_DICTATE_WAV) {
        $cur = [JcodePlus.Mic]::DefaultId()
        if ($cur -ne $wantMic) {
            try {
                [JcodePlus.Mic]::SetDefault($wantMic)
                $previousMic = $cur
                if ($cur) { Set-Content -Path $restoreFile -Value $cur -Encoding ASCII }
            } catch {
                Say 'NOTE' "Could not switch microphone, using the Windows default: $($_.Exception.Message)"
            }
        }
    }
    if (-not $env:JCODE_PLUS_DICTATE_WAV) {
        $active = [JcodePlus.Mic]::DefaultId()
        if ($active) { try { $meter = [JcodePlus.Mic]::Open($active) } catch {} }
        if ($null -eq $active) { throw 'no microphone found (Windows has no default recording device)' }
    }

    $engine = "$env:JCODE_PLUS_DICTATE_ENGINE".Trim().ToLowerInvariant()
    if ($engine -eq 'whisper') { Run-Whisper; exit 0 }
    $useSapi = $engine -eq 'sapi' -or $engine -eq 'offline' -or $env:JCODE_PLUS_DICTATE_WAV
    if (-not $useSapi -and $engine -ne 'windows' -and (Test-Path $winrtBrokenFile)) {
        $age = [DateTime]::UtcNow - (Get-Item $winrtBrokenFile).LastWriteTimeUtc
        if ($age.TotalDays -lt 3) {
            $useSapi = $true
            Say 'NOTE' 'Offline engine (Windows dictation is not working on this PC)'
        }
    }
    if (-not $useSapi) {
        try { Run-WinRT; exit 0 }
        catch {
            $msg = $_.Exception.Message
            if ($engine -eq 'windows') { throw "Windows dictation unavailable: $msg" }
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
} finally {
    if ($previousMic) {
        try { [JcodePlus.Mic]::SetDefault($previousMic) } catch {}
        Remove-Item $restoreFile -ErrorAction SilentlyContinue
    }
}
