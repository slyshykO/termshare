#load "build/Versioning.fs"

open System
open System.Diagnostics
open System.IO

let root = __SOURCE_DIRECTORY__

let usage () =
    printfn """Usage
  make.bat <command> [options]
  bash ./make.sh <command> [options]
  dotnet fsi --exec make.fsx -- <command> [options]

Commands
  tools                       Print tool versions
  build [--release]           Build the Rust workspace
  run [--release] -- [args]   Run termshare with the remaining arguments
  test [--release]            Test the workspace and release scripts
  package                     Build and smoke-test a native archive under target/dist
  clean                       Remove Cargo build outputs
  version                     Print the current Git description
  set-version X.Y.Z           Commit the release, tag vX.Y.Z, push main and all tags
                              Requires a clean main branch and a higher release version
  -h, --help                  Show this help"""

let run executable (args: string list) =
    let info = ProcessStartInfo(executable, args)
    info.WorkingDirectory <- root
    info.UseShellExecute <- false
    use child = Process.Start(info)
    child.WaitForExit()
    child.ExitCode

let main (args: string list) =
    let options = args |> List.takeWhile ((<>) "--")
    let tail = args |> List.skip options.Length

    if options.IsEmpty || options |> List.exists (fun arg -> arg = "-h" || arg = "--help") then
        usage ()
        0
    else
        let command = options.Head.ToLowerInvariant()
        let flags = options.Tail
        if not tail.IsEmpty && command <> "run" then
            failwith "Only run accepts arguments after --."

        match command, flags with
        | "help", [] ->
            usage ()
            0
        | "tools", [] ->
            [ "dotnet"; "rustc"; "cargo"; "git" ]
            |> List.map (fun tool -> run tool [ "--version" ])
            |> List.max
        | ("build" | "test"), ([] | [ "--release" ]) ->
            let code = run "cargo" ([ command; "--workspace"; "--locked" ] @ flags)
            if code = 0 && command = "test" then
                run "dotnet" [ "fsi"; "--exec"; "build/Versioning.Tests.fsx" ]
            else
                code
        | "run", ([] | [ "--release" ]) ->
            run "cargo" ([ "run"; "--locked"; "-p"; "termshare" ] @ flags @ tail)
        | "clean", [] -> run "cargo" [ "clean" ]
        | "package", [] ->
            run "cargo" [ "xtask"; "package" ]
        | "version", [] -> run "git" [ "describe"; "--tags"; "--dirty=+"; "--always" ]
        | "set-version", [ version ] ->
            Versioning.setVersion root version
            0
        | "set-version", _ -> failwith "Usage: set-version X.Y.Z"
        | _ -> failwith $"Unknown command or invalid arguments for '{command}'. See --help."

// Loading this script from another FSI session must not run a command or exit it.
let comparison = if OperatingSystem.IsWindows() then StringComparison.OrdinalIgnoreCase else StringComparison.Ordinal
if String.Equals(Path.GetFullPath(fsi.CommandLineArgs.[0]), Path.Combine(root, __SOURCE_FILE__), comparison) then
    try
        fsi.CommandLineArgs.[1..] |> Array.toList |> main |> exit
    with ex ->
        eprintfn "%s" ex.Message
        exit 1
