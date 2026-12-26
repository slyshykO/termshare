// Run after packaging. Each check gets its own daemon and real shell children.
open System
open System.Diagnostics
open System.IO
open System.Text.Json
open System.Threading

let run executable (args: string list) runtime =
    let info = ProcessStartInfo(executable, args)
    info.WorkingDirectory <- Path.GetFullPath(Path.Combine(__SOURCE_DIRECTORY__, ".."))
    info.UseShellExecute <- false
    info.RedirectStandardOutput <- true
    info.RedirectStandardError <- true
    runtime |> Option.iter (fun path -> info.Environment.["TERMSHARE_RUNTIME_DIR"] <- path)
    use child = Process.Start(info)
    let stdout = child.StandardOutput.ReadToEndAsync()
    let stderr = child.StandardError.ReadToEndAsync()
    if not (child.WaitForExit(20000)) then
        child.Kill()
        failwith $"Timed out running {executable} {args}"
    child.ExitCode, stdout.Result.Trim(), stderr.Result.Trim()

let check (code, stdout, stderr) =
    if code <> 0 then failwith $"Command failed with exit code {code}. {stderr}"
    stdout

let json (text: string) = JsonSerializer.Deserialize<JsonElement>(text)
let target = run "cargo" ["metadata"; "--no-deps"; "--format-version"; "1"; "--locked"] None |> check |> json
let host =
    (run "rustc" ["-vV"] None |> check).Split('\n')
    |> Array.find (fun line -> line.StartsWith("host: "))
    |> fun line -> line.Substring(6).Trim()
let exe, shell =
    if OperatingSystem.IsWindows() then "termshare.exe", ["cmd.exe"; "/d"; "/q"]
    else "termshare", ["/bin/sh"]
let binary = Path.Combine(target.GetProperty("target_directory").GetString(), host, "release", exe)

let inspect (daemon: Process) round =
    daemon.Refresh()
    let threads, handles = daemon.Threads.Count, daemon.HandleCount
    printfn "After %d children, %d threads, %d handles, peak working set %d bytes"
        (round * 8) threads handles daemon.PeakWorkingSet64
    threads, handles

let exercise cli invoke (daemon: Process) round =
    let children =
        [ for index in 1..8 do
            let id = cli (["run"; "--detached"; "--name"; $"child{round}-{index}"; "--"] @ shell)
            let info = cli ["info"; id; "--json"] |> json
            if info.GetProperty("state").GetString() <> "running" then failwith "Child exited too soon"
            yield id, info.GetProperty("pid").GetInt32() ]
    let code, _, error = invoke (["run"; "--detached"; "--name"; "overflow"; "--"] @ shell)
    if code = 0 || not ((error: string).Contains("live session limit")) then
        failwith $"Unexpected ninth-session result. {error}"
    for id, pid in children do
        use child = Process.GetProcessById(pid)
        cli ["stop"; id] |> ignore
        child.Refresh()
        if not child.HasExited then failwith $"Child {pid} survived stop"
    let count () = (cli ["list"; "--json"] |> json).GetArrayLength()
    let timer = Stopwatch.StartNew()
    while count () > 8 do
        if timer.Elapsed.TotalSeconds > 5.0 then failwith "Exited session budget exceeded"
        Thread.Sleep 100
    inspect daemon round

let checkResources runtime =
    let invoke args = run binary args (Some runtime)
    let cli = invoke >> check
    cli ["daemon"; "start"] |> ignore
    try
        let record = File.ReadAllText(Path.Combine(runtime, "owner.json")) |> json
        use daemon = Process.GetProcessById(record.GetProperty("pid").GetInt32())
        let cpu = daemon.TotalProcessorTime
        Thread.Sleep 1000
        daemon.Refresh()
        printfn "Idle CPU time in one second %.1f ms" (daemon.TotalProcessorTime - cpu).TotalMilliseconds
        let measure = exercise cli invoke daemon
        let threads, handles = measure 1
        measure 2 |> ignore
        let finalThreads, finalHandles = measure 3
        // Allow platform housekeeping, but catch one leaked worker or handle per session.
        if finalThreads > threads + 4 || finalHandles > handles + 8 then
            failwith "Thread or handle growth after warmup"
    finally
        cli ["daemon"; "stop"; "--force"] |> ignore

let work = Directory.CreateTempSubdirectory("ts-")
try
    checkResources (Path.Combine(work.FullName, "ipc"))
finally
    work.Delete(true)
