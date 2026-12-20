using System.Diagnostics;
using System.Runtime.InteropServices;

internal static class Program
{
    private static int Main(string[] args)
    {
        if (!TryResolveRid(out var rid, out var binaryName))
        {
            Console.Error.WriteLine(
                $"csfmt: unsupported platform ({RuntimeInformation.OSDescription}, {RuntimeInformation.ProcessArchitecture}).");
            Console.Error.WriteLine(
                "Supported RIDs: osx-arm64, osx-x64, linux-x64, linux-arm64, win-x64.");
            Console.Error.WriteLine(
                "You can build from source with `cargo build --release --bin csfmt` or download releases from https://github.com/overjt/csfmt/releases.");
            return 1;
        }

        var binaryPath = Path.Combine(AppContext.BaseDirectory, "native", rid, binaryName);
        if (!File.Exists(binaryPath))
        {
            Console.Error.WriteLine($"csfmt: native binary not found for '{rid}' at '{binaryPath}'.");
            Console.Error.WriteLine(
                "If you built Csfmt.Tool locally without bundled native binaries, copy the compiled Rust binary to:");
            Console.Error.WriteLine($"  packaging/dotnet-tool/native/{rid}/{binaryName}");
            Console.Error.WriteLine(
                "Or install a prebuilt release from https://github.com/overjt/csfmt/releases.");
            return 1;
        }

        EnsureExecutableOnUnix(binaryPath);

        var startInfo = new ProcessStartInfo
        {
            FileName = binaryPath,
            UseShellExecute = false,
        };

        foreach (var arg in args)
        {
            startInfo.ArgumentList.Add(arg);
        }

        using var process = new Process { StartInfo = startInfo };

        ConsoleCancelEventHandler cancelHandler = (_, e) =>
        {
            // Keep the wrapper alive while the child handles SIGINT/CTRL_C so we propagate its exit code.
            e.Cancel = true;
        };

        Console.CancelKeyPress += cancelHandler;
        try
        {
            if (!process.Start())
            {
                Console.Error.WriteLine($"csfmt: failed to start '{binaryPath}'.");
                return 1;
            }

            process.WaitForExit();
            return process.ExitCode;
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine($"csfmt: error launching '{binaryPath}': {ex.Message}");
            return 1;
        }
        finally
        {
            Console.CancelKeyPress -= cancelHandler;
        }
    }

    private static bool TryResolveRid(out string rid, out string binaryName)
    {
        var arch = RuntimeInformation.ProcessArchitecture;

        if (RuntimeInformation.IsOSPlatform(OSPlatform.OSX))
        {
            binaryName = "csfmt";
            if (arch == Architecture.Arm64)
            {
                rid = "osx-arm64";
                return true;
            }
            if (arch == Architecture.X64)
            {
                rid = "osx-x64";
                return true;
            }
        }
        else if (RuntimeInformation.IsOSPlatform(OSPlatform.Linux))
        {
            binaryName = "csfmt";
            if (arch == Architecture.X64)
            {
                rid = "linux-x64";
                return true;
            }
            if (arch == Architecture.Arm64)
            {
                rid = "linux-arm64";
                return true;
            }
        }
        else if (RuntimeInformation.IsOSPlatform(OSPlatform.Windows))
        {
            binaryName = "csfmt.exe";
            if (arch == Architecture.X64)
            {
                rid = "win-x64";
                return true;
            }
        }

        rid = string.Empty;
        binaryName = string.Empty;
        return false;
    }

    private static void EnsureExecutableOnUnix(string path)
    {
        if (OperatingSystem.IsWindows())
        {
            return;
        }

        try
        {
            var mode = File.GetUnixFileMode(path);
            if ((mode & UnixFileMode.UserExecute) == 0)
            {
                File.SetUnixFileMode(
                    path,
                    mode | UnixFileMode.UserExecute | UnixFileMode.GroupExecute | UnixFileMode.OtherExecute);
            }
        }
        catch (UnauthorizedAccessException)
        {
            // Ignore when installed in a read-only shared store where execute bits are already managed.
        }
        catch (IOException)
        {
            // Ignore non-fatal permission errors and let Process.Start report if execution fails.
        }
    }
}
