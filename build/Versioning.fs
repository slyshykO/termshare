module Versioning

open System
open System.Diagnostics
open System.IO
open System.Text
open System.Text.RegularExpressions

let private git root (args: string list) =
    let info = ProcessStartInfo("git", args)
    info.WorkingDirectory <- root
    info.UseShellExecute <- false
    info.RedirectStandardOutput <- true
    info.RedirectStandardError <- true
    info.StandardOutputEncoding <- Encoding.UTF8
    use child = Process.Start(info)
    let stdout = child.StandardOutput.ReadToEndAsync()
    let stderr = child.StandardError.ReadToEndAsync()
    child.WaitForExit()
    if child.ExitCode <> 0 then
        let command = String.concat " " args
        failwith $"git {command} failed: {stderr.Result.Trim()}"

    stdout.Result.TrimEnd('\r', '\n')

let private release = Regex(@"\A(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}\z")

let private numbers (version: string) =
    version.Split('.') |> Array.map (fun n -> Numerics.BigInteger.Parse n)

let private validate root (version: string) =
    if not (release.IsMatch version) || numbers version |> Array.exists (fun n -> n > bigint UInt64.MaxValue) then
        failwith "Expected a release version X.Y.Z (for example, 0.4.2)."

    if git root [ "rev-parse"; "--show-prefix" ] <> "" then
        failwith "Run set-version in the Termshare repository, not a nested source copy."

    if git root [ "rev-parse"; "--abbrev-ref"; "HEAD" ] <> "main" then
        failwith "set-version requires the main branch."

    if git root [ "status"; "--porcelain=v1"; "--untracked-files=all"; "--ignore-submodules=none" ] <> "" then
        failwith "set-version requires a clean Git checkout, including untracked files."

    // Both the original bare tags and v-prefixed releases count, even off this branch.
    let releases =
        (git root [ "tag"; "--list" ]).Split('\n', StringSplitOptions.RemoveEmptyEntries)
        |> Array.map (fun tag -> if tag.StartsWith("v") then tag.Substring(1) else tag)
        |> Array.filter (fun tag -> release.IsMatch tag)

    if Array.contains version releases then
        failwith $"Release tag v{version} or {version} already exists."

    if releases.Length > 0 then
        let latest = Array.maxBy numbers releases
        if numbers version <= numbers latest then
            failwith $"Release version {version} must be greater than the latest release {latest}."

    git root [ "var"; "GIT_AUTHOR_IDENT" ] |> ignore
    git root [ "var"; "GIT_COMMITTER_IDENT" ] |> ignore

// Edit just the version token in the relevant TOML tables. Member manifests
// inherit the workspace version, and registry entries may share a local name.
let private workspaceTable = Regex(@"(?ms)^\[workspace\.package\][^\n]*\n.*?(?=^\[|\z)")
let private packageTable = Regex(@"(?ms)^\[package\][^\n]*\n.*?(?=^\[|\z)")
let private lockTable = Regex(@"(?ms)^\[\[package\]\][^\n]*\n.*?(?=^\[|\z)")
let private nameField = Regex("""(?m)^[ \t]*name[ \t]*=[ \t]*["']([^"'\r\n]+)["']""")
let private versionField = Regex("""(?m)^[ \t]*version[ \t]*=[ \t]*["']([^"'\r\n]+)["']""")

let private replaceVersion version (table: string) =
    let fields = versionField.Matches table
    if fields.Count <> 1 then
        failwith "Expected exactly one explicit version in the Cargo table."
    let value = fields.[0].Groups.[1]
    table.Remove(value.Index, value.Length).Insert(value.Index, version)

let private releaseEdits root version =
    let read path = File.ReadAllText(Path.Combine(root, path))
    let manifest = read "Cargo.toml"
    let lockfile = read "Cargo.lock"
    if (workspaceTable.Matches manifest).Count <> 1 then
        failwith "Expected one [workspace.package] in Cargo.toml."

    let localNames =
        (git root [ "ls-files"; "-z"; "--"; "crates/*/Cargo.toml" ]).Split('\000', StringSplitOptions.RemoveEmptyEntries)
        |> Array.map (fun path ->
            let table = (packageTable.Match(read path)).Value
            let name = nameField.Match table
            if not name.Success || not (Regex.IsMatch(table, @"(?m)^version\.workspace\s*=\s*true\b")) then
                failwith $"Expected {path} to inherit the workspace version."
            name.Groups.[1].Value)
        |> Set.ofArray

    let mutable missing = localNames
    let rewritePackage (block: Match) =
        let name = (nameField.Match block.Value).Groups.[1].Value
        if localNames.Contains name && not (Regex.IsMatch(block.Value, @"(?m)^[ \t]*source\s*=")) then
            missing <- missing.Remove name
            replaceVersion version block.Value
        else
            block.Value

    let updated = lockTable.Replace(lockfile, MatchEvaluator rewritePackage)
    if localNames.IsEmpty || not missing.IsEmpty then
        failwith "Expected a Cargo.lock entry for each tracked workspace crate."

    [ "Cargo.toml", manifest, workspaceTable.Replace(manifest, MatchEvaluator(fun m -> replaceVersion version m.Value))
      "Cargo.lock", lockfile, updated ]
    |> List.filter (fun (_, before, after) -> before <> after)

let setVersion root version =
    validate root version
    let tag = "v" + version
    let head = git root [ "rev-parse"; "HEAD" ]
    let edits = releaseEdits root version
    try
        for path, _, content in edits do
            File.WriteAllText(Path.Combine(root, path), content)
            printfn "Updated %s" path

        // An untagged commit can already contain the intended release version.
        git root [ "commit"; "--only"; "--allow-empty"; "-m"; "Release " + tag; "--"; "Cargo.toml"; "Cargo.lock" ]
        |> printfn "%s"
    with _ ->
        // Undo only our own writes if a hook rejects the commit.
        if git root [ "rev-parse"; "HEAD" ] = head then
            for path, original, written in edits do
                let fullPath = Path.Combine(root, path)
                if File.Exists fullPath && File.ReadAllText fullPath = written then
                    File.WriteAllText(fullPath, original)
        reraise ()

    git root [ "tag"; tag ] |> ignore
    printfn "Created release commit and tag %s" tag

    try
        git root [ "push" ] |> ignore
        git root [ "push"; "--tags" ] |> ignore
    with ex ->
        failwith $"Release commit and tag {tag} exist locally, but pushing failed. Resolve the Git error, then retry git push and git push --tags. Do not rerun set-version for this release.\n{ex.Message}"

    printfn "Pushed release commit and tags for %s" tag
