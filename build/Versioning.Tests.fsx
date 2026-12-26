#load "Versioning.fs"

open System
open System.Diagnostics
open System.IO

// Keep all refs, configuration and pushes inside the disposable fixture.
let temp = Directory.CreateTempSubdirectory("termshare-release-")
let root = Directory.CreateDirectory(Path.Combine(temp.FullName, "working copy")).FullName
let remote = Path.Combine(temp.FullName, "origin.git")

for name in [ "GIT_DIR"; "GIT_WORK_TREE"; "GIT_INDEX_FILE"; "GIT_COMMON_DIR"; "GIT_CONFIG_COUNT" ] do
    Environment.SetEnvironmentVariable(name, null)
Environment.SetEnvironmentVariable("GIT_CONFIG_NOSYSTEM", "1")
Environment.SetEnvironmentVariable("GIT_CONFIG_GLOBAL", Path.Combine(temp.FullName, "no-config"))
Environment.SetEnvironmentVariable("GIT_ALLOW_PROTOCOL", "file")

let gitAt dir (args: string list) =
    let info = ProcessStartInfo("git", args)
    info.WorkingDirectory <- dir
    info.UseShellExecute <- false
    info.RedirectStandardOutput <- true
    info.RedirectStandardError <- true
    use child = Process.Start(info)
    let output = child.StandardOutput.ReadToEndAsync()
    let errors = child.StandardError.ReadToEndAsync()
    child.WaitForExit()
    if child.ExitCode <> 0 then failwith errors.Result
    output.Result.TrimEnd('\r', '\n')

let git = gitAt root
let run args = git args |> ignore
let check condition message = if not condition then failwith message
let write file (content: string) = File.WriteAllText(Path.Combine(root, file), content)
let read file = File.ReadAllText(Path.Combine(root, file))

let manifest version =
    $"[workspace.package]\nversion = \"{version}\" # release\n\n[dependencies.example]\nversion = \"7.0.0\"\n"

let lockfile version =
    $"version = 4\n\n[[package]]\nname = \"demo\"\nversion = \"{version}\"\n\n[[package]]\nname = \"demo\"\nversion = \"1.0.0\"\nsource = \"registry+https://example.invalid\"\n"

let expectError (message: string) version =
    let error =
        try
            Versioning.setVersion root version
            ""
        with ex -> ex.Message
    check (error.Contains(message)) $"Expected '{message}' for '{version}', got '{error}'"

let snapshot () =
    git [ "show-ref" ], git [ "status"; "--porcelain"; "-uall" ], gitAt remote [ "show-ref" ],
    read "Cargo.toml", read "Cargo.lock"

let reject message version =
    let before = snapshot ()
    expectError message version
    check (snapshot () = before) "Rejected release changed the checkout or refs"

try
    printfn "Testing releases in a temporary Git repository with a local-only remote."
    run [ "init"; "-b"; "main" ]
    run [ "config"; "user.name"; "Release Test" ]
    run [ "config"; "user.email"; "release@example.invalid" ]
    run [ "config"; "core.autocrlf"; "false" ]
    run [ "config"; "status.showUntrackedFiles"; "no" ]
    run [ "init"; "--bare"; remote ]
    run [ "remote"; "add"; "origin"; remote ]
    Directory.CreateDirectory(Path.Combine(root, "crates/demo")) |> ignore
    let memberToml = "[package]\nname = \"demo\"\nversion.workspace = true\n"
    write "crates/demo/Cargo.toml" memberToml
    write "Cargo.toml" (manifest "0.1.0")
    write "Cargo.lock" (lockfile "0.1.0")
    run [ "add"; "." ]
    run [ "commit"; "-m"; "Fixture" ]
    run [ "push"; "-u"; "origin"; "main" ]
    run [ "tag"; "0.1.0" ]
    run [ "tag"; "v0.9.9" ]
    run [ "tag"; "preview" ]

    for invalid in [ "v1.0.0"; "1.2"; "1.2.3-beta"; "01.2.3"; "1.0.0+build" ] do
        reject "Expected a release version" invalid
    reject "already exists" "0.1.0"
    reject "already exists" "0.9.9"
    reject "greater than the latest release 0.9.9" "0.2.0"
    run [ "switch"; "-c"; "other" ]
    reject "main branch" "1.0.0"
    run [ "switch"; "--detach" ]
    reject "main branch" "1.0.0"
    run [ "switch"; "main" ]
    write "new.txt" "untracked"
    reject "clean Git checkout" "1.0.0"
    File.Delete(Path.Combine(root, "new.txt"))
    write "Cargo.toml" (manifest "0.2.0")
    reject "clean Git checkout" "1.0.0"
    run [ "add"; "Cargo.toml" ]
    reject "clean Git checkout" "1.0.0"
    write "Cargo.toml" (manifest "0.1.0")
    run [ "add"; "Cargo.toml" ]

    // A commit failure must restore both original files and leave the index clean.
    run [ "config"; "commit.gpgSign"; "true" ]
    run [ "config"; "gpg.program"; Path.Combine(temp.FullName, "missing-signer") ]
    reject "git commit" "0.10.0"
    run [ "config"; "commit.gpgSign"; "false" ]

    Versioning.setVersion root "0.10.0"
    check (read "Cargo.toml" = manifest "0.10.0") "Changed dependency version or formatting"
    check (read "Cargo.lock" = lockfile "0.10.0") "Changed third-party lock entry"
    check (read "crates/demo/Cargo.toml" = memberToml) "Lost workspace inheritance"
    let head = git [ "rev-parse"; "HEAD" ]
    check (git [ "status"; "--porcelain" ] = "") "Release left local edits"
    check (git [ "log"; "-1"; "--format=%s" ] = "Release v0.10.0") "Wrong commit message"
    check (gitAt remote [ "rev-parse"; "refs/heads/main" ] = head) "Missing remote release commit"
    check (gitAt remote [ "rev-parse"; "refs/tags/v0.10.0" ] = head) "Wrong remote tag"
    check (gitAt remote [ "rev-parse"; "preview" ] = git [ "rev-parse"; "preview" ]) "Other tags missing"

    // The branch can succeed even if a conflicting remote tag rejects the second push.
    gitAt remote [ "tag"; "v0.11.0"; head ] |> ignore
    expectError "Do not rerun set-version" "0.11.0"
    let pushed = git [ "rev-parse"; "HEAD" ]
    check (gitAt remote [ "rev-parse"; "main" ] = pushed) "Release commit was not pushed first"
    check (gitAt remote [ "rev-parse"; "v0.11.0" ] = head) "Remote tag was overwritten"
    check (git [ "rev-parse"; "v0.11.0" ] = pushed) "Local tag lost on conflict"

    run [ "remote"; "set-url"; "--push"; "origin"; Path.Combine(temp.FullName, "missing.git") ]
    expectError "Do not rerun set-version" "1.0.0"
    check (git [ "rev-parse"; "v1.0.0" ] = git [ "rev-parse"; "HEAD" ]) "Local release lost after push failure"
    check (gitAt remote [ "rev-parse"; "main" ] = pushed) "Failed push changed the remote"
    printfn "Release workflow tests passed."
finally
    // Git marks object files read-only on Windows.
    if temp.Parent.FullName = DirectoryInfo(Path.GetTempPath()).FullName.TrimEnd(Path.DirectorySeparatorChar)
       && temp.Name.StartsWith("termshare-release-") && isNull temp.LinkTarget then
        if OperatingSystem.IsWindows() then
            for file in temp.EnumerateFiles("*", SearchOption.AllDirectories) do
                file.IsReadOnly <- false
        temp.Delete(true)
