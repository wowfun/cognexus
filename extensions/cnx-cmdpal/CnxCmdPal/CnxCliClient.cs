using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization.Metadata;
using System.Threading;
using System.Threading.Tasks;

namespace CnxCmdPal;

public interface ICnxCliClient
{
    Task<CnxEnvelope<CnxSearchReport>> SearchAsync(
        string query,
        int limit,
        CancellationToken cancellationToken);

    Task<CnxEnvelope<CnxGetOutcome>> GetCardAsync(
        string idOrTerm,
        CancellationToken cancellationToken);

    Task<CnxEnvelope<CnxOpenOutcome>> OpenInObsidianAsync(
        string idOrTerm,
        bool dryRunUri,
        CancellationToken cancellationToken);

    Task<CnxEnvelope<CnxCaptureOutcome>> CaptureAsync(
        string text,
        string? targetFile,
        bool allowPublicWrite,
        CancellationToken cancellationToken);
}

/// <summary>
/// Invokes the native Windows <c>cnx.exe --json</c> binary so Command Palette shares the exact
/// per-OS SQLite WAL cache (<c>%LOCALAPPDATA%\cnx\cache\&lt;vault_id&gt;\</c>) and write gates
/// with <c>cnx.exe</c> and <c>cnx-float.exe</c>.
/// </summary>
public sealed class CnxCliClient : ICnxCliClient
{
    private readonly Lock _resolveLock = new();
    private string? _cachedExecutablePath;

    public Task<CnxEnvelope<CnxSearchReport>> SearchAsync(
        string query,
        int limit,
        CancellationToken cancellationToken)
    {
        var args = new List<string>(6)
        {
            "--json",
            "search",
            "--limit",
            limit.ToString(),
            "--",
            query,
        };
        return InvokeJsonAsync(
            args,
            CnxJsonContext.Default.CnxEnvelopeCnxSearchReport,
            cancellationToken);
    }

    public Task<CnxEnvelope<CnxGetOutcome>> GetCardAsync(
        string idOrTerm,
        CancellationToken cancellationToken)
    {
        var args = new List<string>(5)
        {
            "--json",
            "get",
            "--full",
            "--",
            idOrTerm,
        };
        return InvokeJsonAsync(
            args,
            CnxJsonContext.Default.CnxEnvelopeCnxGetOutcome,
            cancellationToken);
    }

    public Task<CnxEnvelope<CnxOpenOutcome>> OpenInObsidianAsync(
        string idOrTerm,
        bool dryRunUri,
        CancellationToken cancellationToken)
    {
        var args = new List<string>(5)
        {
            "--json",
            "open",
        };
        if (dryRunUri)
        {
            args.Add("--dry-run-uri");
        }

        args.Add("--");
        args.Add(idOrTerm);
        return InvokeJsonAsync(
            args,
            CnxJsonContext.Default.CnxEnvelopeCnxOpenOutcome,
            cancellationToken);
    }

    public Task<CnxEnvelope<CnxCaptureOutcome>> CaptureAsync(
        string text,
        string? targetFile,
        bool allowPublicWrite,
        CancellationToken cancellationToken)
    {
        var args = new List<string>(9)
        {
            "--json",
            "cap",
            "--raw",
        };
        if (!string.IsNullOrWhiteSpace(targetFile))
        {
            args.Add("--file");
            args.Add(targetFile.Trim());
        }

        if (allowPublicWrite)
        {
            args.Add("--allow-public-write");
        }

        args.Add("--");
        args.Add(text);

        return InvokeJsonAsync(
            args,
            CnxJsonContext.Default.CnxEnvelopeCnxCaptureOutcome,
            cancellationToken);
    }

    private (string? ExecutablePath, string? ErrorMessage) GetOrResolveExecutable()
    {
        lock (_resolveLock)
        {
            if (_cachedExecutablePath is not null && File.Exists(_cachedExecutablePath))
            {
                return (_cachedExecutablePath, null);
            }

            var (resolved, error) = ResolveCnxExecutable();
            _cachedExecutablePath = resolved;
            return (resolved, error);
        }
    }

    private static string ResolveWorkingDirectory()
    {
        var envVault = Environment.GetEnvironmentVariable("CNX_VAULT")?.Trim();
        if (!string.IsNullOrEmpty(envVault) && Directory.Exists(envVault))
        {
            return envVault;
        }

        var userProfile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (!string.IsNullOrEmpty(userProfile) && Directory.Exists(userProfile))
        {
            return userProfile;
        }

        return Path.GetTempPath();
    }

    private async Task<CnxEnvelope<T>> InvokeJsonAsync<T>(
        IReadOnlyList<string> args,
        JsonTypeInfo<CnxEnvelope<T>> typeInfo,
        CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();

        var (executablePath, executableError) = GetOrResolveExecutable();
        if (executablePath is null)
        {
            return new CnxEnvelope<T>
            {
                Ok = false,
                ErrorCode = "cnx_binary_not_found",
                Message = executableError ?? "cnx.exe was not found on PATH or CNX_CLI_PATH.",
            };
        }

        var psi = new ProcessStartInfo
        {
            FileName = executablePath,
            WorkingDirectory = ResolveWorkingDirectory(),
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };

        foreach (var arg in args)
        {
            psi.ArgumentList.Add(arg);
        }

        using var process = new Process { StartInfo = psi };
        try
        {
            process.Start();
        }
        catch (Exception ex)
        {
            return new CnxEnvelope<T>
            {
                Ok = false,
                ErrorCode = "cnx_spawn_failed",
                Message = $"Failed to start '{executablePath}': {ex.Message}",
            };
        }

        using var stdoutReader = process.StandardOutput;
        using var stderrReader = process.StandardError;

        var stdoutTask = stdoutReader.ReadToEndAsync(CancellationToken.None);
        var stderrTask = stderrReader.ReadToEndAsync(CancellationToken.None);
        _ = stdoutTask.ContinueWith(static t => _ = t.Exception, TaskContinuationOptions.OnlyOnFaulted);
        _ = stderrTask.ContinueWith(static t => _ = t.Exception, TaskContinuationOptions.OnlyOnFaulted);

        try
        {
            await process.WaitForExitAsync(cancellationToken).ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            // Terminate the entire child process tree synchronously before `using var process`
            // disposes the SafeProcessHandle, preventing disposal races or orphaned subprocesses.
            TryKillProcessTree(process);
            throw;
        }

        var stdout = await stdoutTask.ConfigureAwait(false);
        var stderr = await stderrTask.ConfigureAwait(false);

        cancellationToken.ThrowIfCancellationRequested();

        var exitCode = process.ExitCode;
        if (!string.IsNullOrWhiteSpace(stdout))
        {
            try
            {
                var envelope = JsonSerializer.Deserialize(stdout, typeInfo);
                if (envelope is not null)
                {
                    if (envelope.SchemaVersion is not (0 or 1))
                    {
                        return new CnxEnvelope<T>
                        {
                            SchemaVersion = envelope.SchemaVersion,
                            Ok = false,
                            ExitCode = exitCode,
                            ErrorCode = "unsupported_cli_schema",
                            Message = $"Unsupported cnx.exe JSON schema_version {envelope.SchemaVersion} (expected 1).",
                        };
                    }

                    envelope.ExitCode = exitCode;
                    return envelope;
                }
            }
            catch (JsonException ex)
            {
                return new CnxEnvelope<T>
                {
                    Ok = false,
                    ExitCode = exitCode,
                    ErrorCode = "invalid_cli_json",
                    Message = string.IsNullOrWhiteSpace(stderr)
                        ? $"cnx.exe returned malformed JSON (exit {exitCode}): {ex.Message}"
                        : $"cnx.exe returned malformed JSON (exit {exitCode}): {stderr.Trim()}",
                };
            }
        }

        return new CnxEnvelope<T>
        {
            Ok = false,
            ExitCode = exitCode,
            ErrorCode = "cli_invocation_failed",
            Message = string.IsNullOrWhiteSpace(stderr)
                ? $"cnx.exe exited with code {exitCode}"
                : stderr.Trim(),
        };
    }

    private static (string? ExecutablePath, string? ErrorMessage) ResolveCnxExecutable()
    {
        var envOverride = Environment.GetEnvironmentVariable("CNX_CLI_PATH")?.Trim();
        if (!string.IsNullOrEmpty(envOverride))
        {
            if (File.Exists(envOverride))
            {
                return (Path.GetFullPath(envOverride), null);
            }

            return (null, $"CNX_CLI_PATH points to a missing file: '{envOverride}'.");
        }

        var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (!string.IsNullOrEmpty(localAppData))
        {
            var programCandidate = Path.Combine(localAppData, "Programs", "cnx", "cnx.exe");
            if (File.Exists(programCandidate))
            {
                return (programCandidate, null);
            }
        }

        var pathEnv = Environment.GetEnvironmentVariable("PATH");
        if (!string.IsNullOrEmpty(pathEnv))
        {
            foreach (var rawDir in pathEnv.Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries))
            {
                var dir = rawDir.Trim().Trim('"');
                if (string.IsNullOrEmpty(dir) || !Path.IsPathFullyQualified(dir))
                {
                    continue;
                }

                var candidate = Path.Combine(dir, "cnx.exe");
                if (File.Exists(candidate))
                {
                    return (candidate, null);
                }
            }
        }

        var userProfile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (!string.IsNullOrEmpty(userProfile))
        {
            var cargoCandidate = Path.Combine(userProfile, ".cargo", "bin", "cnx.exe");
            if (File.Exists(cargoCandidate))
            {
                return (cargoCandidate, null);
            }
        }

        return (null, "cnx.exe not found. Add cnx.exe to PATH or set CNX_CLI_PATH.");
    }

    private static void TryKillProcessTree(Process process)
    {
        try
        {
            if (!process.HasExited)
            {
                process.Kill(entireProcessTree: true);
            }
        }
        catch
        {
            // Process already exited or could not be signalled.
        }
    }
}
