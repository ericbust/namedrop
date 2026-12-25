using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows;

namespace NamedropSetup
{
    public partial class Engine
    {
        private const int ExUsage = 64;
        private const int ExDataErr = 65;

        private const string ManifestResourceName = "NamedropSetup.Payload.manifest.json.gz";
        private const string MaintenanceExeName = "Namedrop-Setup.exe";

        private const int MaxRuntimeEntries = 1000;
        private const long MaxSingleFileBytes = 256L * 1024L * 1024L;
        private const long MaxTotalExtractBytes = 512L * 1024L * 1024L;

        private const uint InvalidFileAttributes = 0xFFFFFFFFu;
        private const uint FileAttributeDirectory = 0x00000010u;
        private const uint FileAttributeReparsePoint = 0x00000400u;
        private const uint LoadLibrarySearchUserDirs = 0x00000400u;
        private const uint LoadLibrarySearchSystem32 = 0x00000800u;
        private const uint BaseSearchPathEnableSafeSearchMode = 0x00000001u;
        private const uint BaseSearchPathPermanent = 0x00008000u;
        private const uint SddlRevision1 = 1u;
        private const int ErrorAlreadyExists = 183;
        private const int ErrorInsufficientBuffer = 122;

        private static readonly Regex ArchiveNameRegex = new Regex(
            @"^namedrop-(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-exp\.(?:0|[1-9][0-9]*))?-x86_64-pc-windows-msvc\.zip$",
            RegexOptions.CultureInvariant);

        private static readonly Regex Sha256Regex = new Regex(
            @"^[0-9a-f]{64}$",
            RegexOptions.CultureInvariant);

        private static readonly Regex UrlSchemeRegex = new Regex(
            @"^[A-Za-z][A-Za-z0-9+.-]*://",
            RegexOptions.CultureInvariant);

        private static readonly HashSet<string> ValidActions = new HashSet<string>(StringComparer.Ordinal)
        {
            "detect",
            "install",
            "repair",
            "update",
            "uninstall"
        };

        private static readonly HashSet<string> ValidHostIds = new HashSet<string>(StringComparer.Ordinal)
        {
            "rex",
            "desktop",
            "tui"
        };

        private static readonly HashSet<string> WindowsReservedNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "CON", "PRN", "AUX", "NUL",
            "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
            "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"
        };

        // Static PowerShell script for deferred self-deletion of dest\Namedrop-Setup.exe.
        // Receives all inputs solely via environment variables (zero shell path interpolation).
        private const string SelfDeleteScript =
            "$ErrorActionPreference = 'SilentlyContinue'\n" +
            "$pidText = [Environment]::GetEnvironmentVariable('NAMEDROP_SELF_DELETE_PID')\n" +
            "$target = [Environment]::GetEnvironmentVariable('NAMEDROP_SELF_DELETE_PATH')\n" +
            "$expectedSha = [Environment]::GetEnvironmentVariable('NAMEDROP_SELF_DELETE_SHA256')\n" +
            "if ([string]::IsNullOrWhiteSpace($pidText) -or [string]::IsNullOrWhiteSpace($target) -or [string]::IsNullOrWhiteSpace($expectedSha)) { exit 0 }\n" +
            "$parentPid = 0\n" +
            "if (-not [int]::TryParse($pidText, [ref]$parentPid)) { exit 0 }\n" +
            "try {\n" +
            "  $proc = [System.Diagnostics.Process]::GetProcessById($parentPid)\n" +
            "  if ($null -ne $proc) { $null = $proc.WaitForExit(15000) }\n" +
            "} catch {}\n" +
            "for ($i = 0; $i -lt 40; $i++) {\n" +
            "  if (-not [System.IO.File]::Exists($target)) { exit 0 }\n" +
            "  try {\n" +
            "    $attrs = [System.IO.File]::GetAttributes($target)\n" +
            "    if (($attrs -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { exit 0 }\n" +
            "    $sha = [System.Security.Cryptography.SHA256]::Create()\n" +
            "    try {\n" +
            "      $fs = [System.IO.File]::Open($target, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)\n" +
            "      try {\n" +
            "        $hashBytes = $sha.ComputeHash($fs)\n" +
            "      } finally {\n" +
            "        $fs.Dispose()\n" +
            "      }\n" +
            "    } finally {\n" +
            "      $sha.Dispose()\n" +
            "    }\n" +
            "    $actualSha = ([System.BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()\n" +
            "    if ($actualSha -ne $expectedSha.ToLowerInvariant()) { exit 0 }\n" +
            "    [System.IO.File]::Delete($target)\n" +
            "    if (-not [System.IO.File]::Exists($target)) { exit 0 }\n" +
            "  } catch {}\n" +
            "  [System.Threading.Thread]::Sleep(250)\n" +
            "}\n";

        private static readonly object ExtractLock = new object();
        private static readonly object StateLock = new object();
        private static readonly object LogLock = new object();

        private static ExtractedWorkspace _workspace;
        private static bool _silentMode;
        private static string _testRoot;
        private static string _logFilePath;
        private static string _runningSetupExePath;
        private static string _pendingSelfDeletePath;
        private static string _pendingSelfDeleteSha256;
        private static int _selfDeleteDispatched;
        private static int _processExitHooked;

        // Implemented by BuildInfo.g.cs generated during scripts/build_windows_setup.py.
        static partial void PopulateCompiledManifestHash(ref string expectedHash);

        [STAThread]
        public static int Main(string[] args)
        {
            HardenProcessDllSearch();
            HookProcessExit();

            try
            {
                _runningSetupExePath = ResolveRunningExecutablePath();
            }
            catch (Exception ex)
            {
                ReportFatalError("Failed to determine running setup executable path: " + ex.Message);
                return 1;
            }

            ParsedOptions options;
            try
            {
                options = ParseArguments(args ?? new string[0]);
            }
            catch (CliUsageException ex)
            {
                ReportFatalError(ex.Message);
                return ex.ExitCode;
            }

            if (options.ShowHelp)
            {
                Console.Out.WriteLine(UsageText());
                return 0;
            }

            lock (StateLock)
            {
                _silentMode = options.Silent;
                _testRoot = options.Silent ? options.TestRoot : null;
                _logFilePath = options.LogFile;
            }

            WriteLog(string.Format(
                CultureInfo.InvariantCulture,
                "Startup mode={0} action={1} hosts={2} testRoot={3}",
                options.Silent ? "silent" : "gui",
                options.Action,
                options.Hosts,
                options.Silent && !string.IsNullOrEmpty(options.TestRoot) ? options.TestRoot : "(none)"));

            try
            {
                if (options.Silent)
                {
                    return RunSilent(options);
                }

                Application app = new Application();
                app.ShutdownMode = ShutdownMode.OnMainWindowClose;
                Wizard wizard = new Wizard(options.Action);
                app.MainWindow = wizard;
                int exitCode = app.Run(wizard);
                WriteLog("GUI exited with code " + exitCode.ToString(CultureInfo.InvariantCulture));
                return exitCode;
            }
            catch (SetupBackendException ex)
            {
                WriteLog("Backend failure (exit " + ex.ExitCode.ToString(CultureInfo.InvariantCulture) + "): " + ex.Message);
                ReportFatalError(ex.Message);
                return ex.ExitCode != 0 ? ex.ExitCode : 1;
            }
            catch (Exception ex)
            {
                WriteLog("Unhandled failure: " + ex.ToString());
                ReportFatalError(ex.Message);
                return 1;
            }
            finally
            {
                CleanupTempRoot();
                DispatchPendingSelfDeleteOnce();
            }
        }

        public static string Run(string action, string hosts)
        {
            string normalizedAction = NormalizeAction(action);
            string normalizedHosts = NormalizeHosts(hosts);

            ExtractedWorkspace ws = EnsureExtracted();
            VerifyCoreExtractedFiles(ws);

            string candidateDeletePath = null;
            string candidateDeleteSha256 = null;

            if (string.Equals(normalizedAction, "uninstall", StringComparison.Ordinal))
            {
                TryPrepareSelfDeleteCandidate(ws, out candidateDeletePath, out candidateDeleteSha256);
            }

            BackendResult result = InvokeBackend(ws, normalizedAction, normalizedHosts);
            if (result.ExitCode != 0)
            {
                string message = ExtractFailureMessage(result);
                WriteLog(string.Format(
                    CultureInfo.InvariantCulture,
                    "Action '{0}' failed with exit code {1}: {2}",
                    normalizedAction,
                    result.ExitCode,
                    message));
                throw new SetupBackendException(message, result.ExitCode);
            }

            string trimmedStdout = (result.Stdout ?? string.Empty).Trim();

            if (string.Equals(normalizedAction, "uninstall", StringComparison.Ordinal))
            {
                if (!IsJsonReportedError(trimmedStdout) &&
                    !string.IsNullOrEmpty(candidateDeletePath) &&
                    !string.IsNullOrEmpty(candidateDeleteSha256) &&
                    File.Exists(candidateDeletePath) &&
                    !IsReparsePoint(candidateDeletePath))
                {
                    lock (StateLock)
                    {
                        _pendingSelfDeletePath = candidateDeletePath;
                        _pendingSelfDeleteSha256 = candidateDeleteSha256;
                    }
                    WriteLog("Armed deferred self-deletion for installed maintenance executable: " + candidateDeletePath);
                }
            }
            else if (string.Equals(normalizedAction, "install", StringComparison.Ordinal) ||
                     string.Equals(normalizedAction, "repair", StringComparison.Ordinal) ||
                     string.Equals(normalizedAction, "update", StringComparison.Ordinal))
            {
                lock (StateLock)
                {
                    _pendingSelfDeletePath = null;
                    _pendingSelfDeleteSha256 = null;
                }
            }

            WriteLog(string.Format(
                CultureInfo.InvariantCulture,
                "Action '{0}' succeeded.",
                normalizedAction));
            return trimmedStdout;
        }

        private static int RunSilent(ParsedOptions options)
        {
            try
            {
                string output = Run(options.Action, options.Hosts);
                if (!string.IsNullOrEmpty(output))
                {
                    Console.Out.WriteLine(output);
                }
                return 0;
            }
            catch (SetupBackendException ex)
            {
                Console.Error.WriteLine(ex.Message);
                return ex.ExitCode != 0 ? ex.ExitCode : 1;
            }
            catch (Exception ex)
            {
                WriteLog("Silent execution failed: " + ex.ToString());
                Console.Error.WriteLine(ex.Message);
                return 1;
            }
        }

        private static ParsedOptions ParseArguments(string[] args)
        {
            ParsedOptions opts = new ParsedOptions();
            string explicitAction = null;
            bool hostsSpecified = false;

            for (int i = 0; i < args.Length; i++)
            {
                string arg = args[i];
                if (string.IsNullOrEmpty(arg))
                {
                    continue;
                }

                if (string.Equals(arg, "--help", StringComparison.Ordinal) ||
                    string.Equals(arg, "-h", StringComparison.Ordinal) ||
                    string.Equals(arg, "/?", StringComparison.Ordinal))
                {
                    opts.ShowHelp = true;
                    return opts;
                }

                if (string.Equals(arg, "--silent", StringComparison.Ordinal))
                {
                    opts.Silent = true;
                    continue;
                }

                if (string.Equals(arg, "--install", StringComparison.Ordinal))
                {
                    SetSingleAction(ref explicitAction, "install");
                    continue;
                }

                if (string.Equals(arg, "--detect", StringComparison.Ordinal))
                {
                    SetSingleAction(ref explicitAction, "detect");
                    continue;
                }

                if (string.Equals(arg, "--repair", StringComparison.Ordinal))
                {
                    SetSingleAction(ref explicitAction, "repair");
                    continue;
                }

                if (string.Equals(arg, "--update", StringComparison.Ordinal))
                {
                    SetSingleAction(ref explicitAction, "update");
                    continue;
                }

                if (string.Equals(arg, "--uninstall", StringComparison.Ordinal))
                {
                    SetSingleAction(ref explicitAction, "uninstall");
                    continue;
                }

                string optionValue;
                if (TryReadOptionValue(args, ref i, "--hosts", out optionValue))
                {
                    opts.Hosts = NormalizeHosts(optionValue);
                    hostsSpecified = true;
                    continue;
                }

                if (TryReadOptionValue(args, ref i, "--log", out optionValue))
                {
                    opts.LogFile = ValidateLocalPath(optionValue, "--log", false);
                    continue;
                }

                if (TryReadOptionValue(args, ref i, "--test-root", out optionValue))
                {
                    opts.TestRoot = ValidateLocalPath(optionValue, "--test-root", true);
                    continue;
                }

                throw new CliUsageException("Unknown argument: " + arg, ExUsage);
            }

            if (!opts.Silent)
            {
                if (string.Equals(explicitAction, "detect", StringComparison.Ordinal))
                {
                    throw new CliUsageException("--detect requires --silent.", ExUsage);
                }
                if (hostsSpecified)
                {
                    throw new CliUsageException("--hosts requires --silent.", ExUsage);
                }
                if (!string.IsNullOrEmpty(opts.TestRoot))
                {
                    throw new CliUsageException("--test-root requires --silent.", ExUsage);
                }
            }

            opts.Action = string.IsNullOrEmpty(explicitAction) ? "install" : explicitAction;
            return opts;
        }

        private static void SetSingleAction(ref string currentAction, string nextAction)
        {
            if (!string.IsNullOrEmpty(currentAction) &&
                !string.Equals(currentAction, nextAction, StringComparison.Ordinal))
            {
                throw new CliUsageException(
                    string.Format(
                        CultureInfo.InvariantCulture,
                        "Conflicting action flags: --{0} and --{1}.",
                        currentAction,
                        nextAction),
                    ExUsage);
            }
            currentAction = nextAction;
        }

        private static bool TryReadOptionValue(string[] args, ref int index, string optionName, out string value)
        {
            string arg = args[index];
            if (string.Equals(arg, optionName, StringComparison.Ordinal))
            {
                if (index + 1 >= args.Length)
                {
                    throw new CliUsageException("Missing value for " + optionName + ".", ExUsage);
                }
                index++;
                value = args[index];
                return true;
            }

            string prefix = optionName + "=";
            if (arg.StartsWith(prefix, StringComparison.Ordinal))
            {
                value = arg.Substring(prefix.Length);
                return true;
            }

            value = null;
            return false;
        }

        private static string UsageText()
        {
            return
                "Namedrop Setup for Windows\n" +
                "Usage:\n" +
                "  Namedrop-Setup.exe [--install | --repair | --update | --uninstall] [--log <file>]\n" +
                "  Namedrop-Setup.exe --silent [--install | --detect | --repair | --update | --uninstall]\n" +
                "                     [--hosts <csv>] [--log <file>] [--test-root <absolute-path>]\n" +
                "Host IDs: rex, desktop, tui (none registered by default).";
        }

        private static string NormalizeAction(string action)
        {
            if (string.IsNullOrWhiteSpace(action))
            {
                throw new ArgumentException("Setup action must not be empty.");
            }
            string normalized = action.Trim().ToLowerInvariant();
            if (!ValidActions.Contains(normalized))
            {
                throw new ArgumentException("Unsupported setup action: " + action);
            }
            return normalized;
        }

        private static string NormalizeHosts(string hosts)
        {
            if (string.IsNullOrWhiteSpace(hosts))
            {
                return string.Empty;
            }

            string[] rawParts = hosts.Split(',');
            List<string> ordered = new List<string>();
            HashSet<string> seen = new HashSet<string>(StringComparer.Ordinal);

            for (int i = 0; i < rawParts.Length; i++)
            {
                string token = rawParts[i].Trim().ToLowerInvariant();
                if (token.Length == 0)
                {
                    continue;
                }
                if (!ValidHostIds.Contains(token))
                {
                    throw new CliUsageException(
                        "Unsupported host ID '" + rawParts[i].Trim() + "'. Allowed IDs: rex, desktop, tui.",
                        ExUsage);
                }
                if (seen.Add(token))
                {
                    ordered.Add(token);
                }
            }

            return string.Join(",", ordered.ToArray());
        }

        private static ExtractedWorkspace EnsureExtracted()
        {
            lock (ExtractLock)
            {
                if (_workspace != null)
                {
                    return _workspace;
                }

                Assembly asm = Assembly.GetExecutingAssembly();
                PayloadManifest manifest = LoadAndVerifyManifest(asm);

                string tempRoot = CreateSecureTempDirectory();
                try
                {
                    string pythonDir = Path.Combine(tempRoot, "python");
                    CreateCheckedSubdirectory(pythonDir);

                    ExtractAndVerifyRuntimeZip(asm, manifest, pythonDir);

                    string pythonExePath = Path.Combine(pythonDir, "python.exe");
                    if (!File.Exists(pythonExePath) || IsReparsePoint(pythonExePath))
                    {
                        throw new InvalidOperationException("Bundled Python runtime is missing python.exe.");
                    }
                    string actualPythonSha = ComputeFileSha256(pythonExePath);
                    if (!FixedTimeHexEquals(actualPythonSha, manifest.PythonExeSha256))
                    {
                        throw new SetupBackendException("Bundled python.exe failed SHA-256 verification.", ExDataErr);
                    }

                    Dictionary<string, string> verifiedHashes = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                    verifiedHashes[pythonExePath] = manifest.PythonExeSha256;

                    for (int i = 0; i < manifest.Files.Count; i++)
                    {
                        PayloadFileEntry entry = manifest.Files[i];
                        string destPath = Path.Combine(tempRoot, entry.Name);
                        ExtractAndVerifyPayloadFile(asm, entry, destPath);
                        verifiedHashes[destPath] = entry.Sha256;
                    }

                    string backendPath = Path.Combine(tempRoot, "backend.py");
                    string hostsPath = Path.Combine(tempRoot, "hosts.py");
                    string installWinPath = Path.Combine(tempRoot, "install_windows.py");
                    string archivePath = Path.Combine(tempRoot, manifest.ArchiveName);
                    string sidecarPath = Path.Combine(tempRoot, manifest.SidecarName);

                    if (!File.Exists(backendPath) ||
                        !File.Exists(hostsPath) ||
                        !File.Exists(installWinPath) ||
                        !File.Exists(archivePath) ||
                        !File.Exists(sidecarPath))
                    {
                        throw new InvalidOperationException("Embedded setup payload is incomplete.");
                    }

                    ExtractedWorkspace ws = new ExtractedWorkspace();
                    ws.TempRoot = tempRoot;
                    ws.PythonExePath = pythonExePath;
                    ws.BackendPyPath = backendPath;
                    ws.HostsPyPath = hostsPath;
                    ws.InstallWindowsPyPath = installWinPath;
                    ws.ArchivePath = archivePath;
                    ws.SidecarPath = sidecarPath;
                    ws.ExpectedFileHashes = verifiedHashes;

                    _workspace = ws;
                    WriteLog("Extracted verified payloads into secure temp directory: " + tempRoot);
                    return _workspace;
                }
                catch
                {
                    TryDeleteDirectoryRecursive(tempRoot);
                    throw;
                }
            }
        }

        private static void VerifyCoreExtractedFiles(ExtractedWorkspace ws)
        {
            string[] criticalPaths = new string[]
            {
                ws.PythonExePath,
                ws.BackendPyPath,
                ws.HostsPyPath,
                ws.InstallWindowsPyPath,
                ws.SidecarPath
            };

            for (int i = 0; i < criticalPaths.Length; i++)
            {
                string path = criticalPaths[i];
                if (!File.Exists(path) || IsReparsePoint(path))
                {
                    throw new InvalidOperationException("Extracted setup file missing or replaced by a link: " + Path.GetFileName(path));
                }
                string expected;
                if (!ws.ExpectedFileHashes.TryGetValue(path, out expected))
                {
                    throw new InvalidOperationException("No expected hash recorded for: " + Path.GetFileName(path));
                }
                string actual = ComputeFileSha256(path);
                if (!FixedTimeHexEquals(actual, expected))
                {
                    throw new SetupBackendException("Extracted setup file integrity check failed: " + Path.GetFileName(path), ExDataErr);
                }
            }

            if (!File.Exists(ws.ArchivePath) || IsReparsePoint(ws.ArchivePath))
            {
                throw new InvalidOperationException("Extracted release archive is missing or replaced by a link.");
            }
        }

        private static PayloadManifest LoadAndVerifyManifest(Assembly asm)
        {
            byte[] manifestJsonBytes;
            using (Stream resourceStream = asm.GetManifestResourceStream(ManifestResourceName))
            {
                if (resourceStream == null)
                {
                    throw new InvalidOperationException("Embedded setup manifest resource is missing.");
                }
                using (GZipStream gz = new GZipStream(resourceStream, CompressionMode.Decompress))
                using (MemoryStream ms = new MemoryStream())
                {
                    CopyStreamWithLimit(gz, ms, 1024L * 1024L);
                    manifestJsonBytes = ms.ToArray();
                }
            }

            string expectedManifestHash = null;
            PopulateCompiledManifestHash(ref expectedManifestHash);
            if (!string.IsNullOrEmpty(expectedManifestHash))
            {
                string actualManifestHash = ComputeBytesSha256(manifestJsonBytes);
                if (!FixedTimeHexEquals(actualManifestHash, expectedManifestHash))
                {
                    throw new SetupBackendException("Embedded setup manifest failed integrity verification.", ExDataErr);
                }
            }

            string jsonText = Encoding.UTF8.GetString(manifestJsonBytes);
            JavaScriptSerializer serializer = CreateJsonSerializer();
            IDictionary<string, object> root = serializer.DeserializeObject(jsonText) as IDictionary<string, object>;
            if (root == null)
            {
                throw new InvalidOperationException("Embedded setup manifest is not a valid JSON object.");
            }

            int formatVersion = ReadRequiredInt(root, "format_version");
            if (formatVersion != 1)
            {
                throw new InvalidOperationException("Unsupported embedded setup manifest format version.");
            }

            PayloadManifest manifest = new PayloadManifest();
            manifest.Version = ReadRequiredString(root, "version");
            manifest.ArchiveName = ReadRequiredString(root, "archive_name");
            manifest.SidecarName = ReadRequiredString(root, "sidecar_name");

            if (!ArchiveNameRegex.IsMatch(manifest.ArchiveName))
            {
                throw new InvalidOperationException("Embedded manifest declares an invalid release archive name.");
            }
            if (!string.Equals(manifest.SidecarName, manifest.ArchiveName + ".sha256", StringComparison.Ordinal))
            {
                throw new InvalidOperationException("Embedded manifest declares a mismatched checksum sidecar name.");
            }

            IDictionary<string, object> runtimeObj = ReadRequiredObject(root, "runtime_zip");
            manifest.RuntimeResourceName = ReadRequiredString(runtimeObj, "resource");
            manifest.RuntimeZipSha256 = ReadRequiredSha256(runtimeObj, "sha256");
            manifest.PythonExeSha256 = ReadRequiredSha256(runtimeObj, "python_exe_sha256");

            HashSet<string> allowedFileNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
            {
                "backend.py",
                "hosts.py",
                "install_windows.py",
                manifest.ArchiveName,
                manifest.SidecarName
            };
            HashSet<string> seenNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

            IEnumerable filesArray = ReadRequiredArray(root, "files");
            manifest.Files = new List<PayloadFileEntry>();
            foreach (object item in filesArray)
            {
                IDictionary<string, object> fileObj = item as IDictionary<string, object>;
                if (fileObj == null)
                {
                    throw new InvalidOperationException("Invalid file entry in embedded setup manifest.");
                }

                PayloadFileEntry entry = new PayloadFileEntry();
                entry.Name = ReadRequiredString(fileObj, "name");
                entry.ResourceName = ReadRequiredString(fileObj, "resource");
                entry.Compressed = ReadRequiredBool(fileObj, "compressed");
                entry.ResourceSha256 = ReadRequiredSha256(fileObj, "resource_sha256");
                entry.Sha256 = ReadRequiredSha256(fileObj, "sha256");

                ValidateSingleSafeFileName(entry.Name);
                if (!allowedFileNames.Contains(entry.Name))
                {
                    throw new InvalidOperationException("Unexpected file in embedded setup manifest: " + entry.Name);
                }
                if (!seenNames.Add(entry.Name))
                {
                    throw new InvalidOperationException("Duplicate file in embedded setup manifest: " + entry.Name);
                }

                manifest.Files.Add(entry);
            }

            if (seenNames.Count != allowedFileNames.Count)
            {
                throw new InvalidOperationException("Embedded setup manifest is missing required payload files.");
            }

            return manifest;
        }

        private static void ExtractAndVerifyRuntimeZip(Assembly asm, PayloadManifest manifest, string pythonDir)
        {
            byte[] zipBytes;
            using (Stream resourceStream = asm.GetManifestResourceStream(manifest.RuntimeResourceName))
            {
                if (resourceStream == null)
                {
                    throw new InvalidOperationException("Embedded Python runtime resource is missing.");
                }
                using (MemoryStream ms = new MemoryStream())
                {
                    CopyStreamWithLimit(resourceStream, ms, MaxSingleFileBytes);
                    zipBytes = ms.ToArray();
                }
            }

            string actualRuntimeSha = ComputeBytesSha256(zipBytes);
            if (!FixedTimeHexEquals(actualRuntimeSha, manifest.RuntimeZipSha256))
            {
                throw new SetupBackendException("Embedded Python runtime ZIP failed SHA-256 verification.", ExDataErr);
            }

            string fullPythonDir = Path.GetFullPath(pythonDir);
            string fullPythonPrefix = fullPythonDir.EndsWith("\\", StringComparison.Ordinal)
                ? fullPythonDir
                : fullPythonDir + "\\";

            long totalExtracted = 0;
            HashSet<string> seenLowerPaths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

            using (MemoryStream ms = new MemoryStream(zipBytes, false))
            using (ZipArchive archive = new ZipArchive(ms, ZipArchiveMode.Read))
            {
                if (archive.Entries.Count == 0 || archive.Entries.Count > MaxRuntimeEntries)
                {
                    throw new InvalidOperationException("Embedded Python runtime ZIP has an unexpected entry count.");
                }

                for (int i = 0; i < archive.Entries.Count; i++)
                {
                    ZipArchiveEntry entry = archive.Entries[i];
                    string rawName = entry.FullName;
                    if (string.IsNullOrEmpty(rawName))
                    {
                        throw new InvalidOperationException("Empty entry name in embedded runtime ZIP.");
                    }
                    if (rawName.IndexOf('\\') >= 0)
                    {
                        throw new InvalidOperationException("Backslash not allowed in embedded runtime ZIP entry: " + rawName);
                    }

                    bool isDir = rawName.EndsWith("/", StringComparison.Ordinal);
                    string trimmed = isDir ? rawName.Substring(0, rawName.Length - 1) : rawName;
                    string[] segments = ValidateSafeZipRelativePath(trimmed);

                    int unixMode = (entry.ExternalAttributes >> 16) & 0xFFFF;
                    int fileType = unixMode & 0xF000;
                    if (fileType != 0 && fileType != 0x8000 && fileType != 0x4000)
                    {
                        throw new InvalidOperationException("Refusing non-regular/symlink entry in runtime ZIP: " + rawName);
                    }
                    if ((entry.ExternalAttributes & (int)FileAttributeReparsePoint) != 0)
                    {
                        throw new InvalidOperationException("Refusing reparse-point entry in runtime ZIP: " + rawName);
                    }

                    string relativeWinPath = string.Join("\\", segments);
                    string destPath = Path.GetFullPath(Path.Combine(fullPythonDir, relativeWinPath));
                    if (!destPath.StartsWith(fullPythonPrefix, StringComparison.OrdinalIgnoreCase))
                    {
                        throw new InvalidOperationException("Runtime ZIP entry escapes extraction root: " + rawName);
                    }

                    if (isDir)
                    {
                        EnsureSubdirectoryChainNoLinks(fullPythonDir, segments);
                        continue;
                    }

                    if (!seenLowerPaths.Add(relativeWinPath))
                    {
                        throw new InvalidOperationException("Duplicate or case-colliding entry in runtime ZIP: " + rawName);
                    }

                    if (segments.Length > 1)
                    {
                        string[] parentSegments = new string[segments.Length - 1];
                        Array.Copy(segments, 0, parentSegments, 0, parentSegments.Length);
                        EnsureSubdirectoryChainNoLinks(fullPythonDir, parentSegments);
                    }

                    if (File.Exists(destPath) || Directory.Exists(destPath) || IsReparsePoint(destPath))
                    {
                        throw new InvalidOperationException("Unexpected existing path during runtime extraction: " + rawName);
                    }

                    using (Stream entryStream = entry.Open())
                    using (FileStream fs = new FileStream(destPath, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    {
                        long written = CopyStreamWithLimit(entryStream, fs, MaxSingleFileBytes);
                        totalExtracted += written;
                        if (totalExtracted > MaxTotalExtractBytes)
                        {
                            throw new InvalidOperationException("Embedded runtime ZIP exceeds maximum uncompressed size.");
                        }
                    }
                }
            }
        }

        private static void ExtractAndVerifyPayloadFile(Assembly asm, PayloadFileEntry entry, string destPath)
        {
            byte[] rawResourceBytes;
            using (Stream resourceStream = asm.GetManifestResourceStream(entry.ResourceName))
            {
                if (resourceStream == null)
                {
                    throw new InvalidOperationException("Embedded payload resource is missing: " + entry.ResourceName);
                }
                using (MemoryStream ms = new MemoryStream())
                {
                    CopyStreamWithLimit(resourceStream, ms, MaxSingleFileBytes);
                    rawResourceBytes = ms.ToArray();
                }
            }

            string actualResourceSha = ComputeBytesSha256(rawResourceBytes);
            if (!FixedTimeHexEquals(actualResourceSha, entry.ResourceSha256))
            {
                throw new SetupBackendException("Embedded resource failed SHA-256 verification: " + entry.Name, ExDataErr);
            }

            string actualFileSha;
            using (MemoryStream sourceMs = new MemoryStream(rawResourceBytes, false))
            using (Stream contentStream = entry.Compressed
                ? (Stream)new GZipStream(sourceMs, CompressionMode.Decompress)
                : (Stream)sourceMs)
            using (FileStream fs = new FileStream(destPath, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            using (SHA256 sha = SHA256.Create())
            {
                byte[] buffer = new byte[81920];
                long totalWritten = 0;
                int read;
                while ((read = contentStream.Read(buffer, 0, buffer.Length)) > 0)
                {
                    totalWritten += read;
                    if (totalWritten > MaxSingleFileBytes)
                    {
                        throw new InvalidOperationException("Embedded payload exceeds size limit: " + entry.Name);
                    }
                    sha.TransformBlock(buffer, 0, read, null, 0);
                    fs.Write(buffer, 0, read);
                }
                sha.TransformFinalBlock(new byte[0], 0, 0);
                actualFileSha = BytesToLowerHex(sha.Hash);
            }

            if (!FixedTimeHexEquals(actualFileSha, entry.Sha256))
            {
                throw new SetupBackendException("Extracted payload failed SHA-256 verification: " + entry.Name, ExDataErr);
            }
        }

        private static BackendResult InvokeBackend(ExtractedWorkspace ws, string action, string hostsCsv)
        {
            string setupExe = _runningSetupExePath;
            if (string.IsNullOrEmpty(setupExe))
            {
                setupExe = ResolveRunningExecutablePath();
            }

            List<string> argList = new List<string>
            {
                "-I",
                "-B",
                "-X",
                "utf8",
                ws.BackendPyPath,
                action,
                "--hosts",
                hostsCsv ?? string.Empty,
                "--setup",
                setupExe
            };

            bool passTestRoot;
            string testRootPath;
            lock (StateLock)
            {
                passTestRoot = _silentMode && !string.IsNullOrEmpty(_testRoot);
                testRootPath = _testRoot;
            }
            if (passTestRoot)
            {
                argList.Add("--test-root");
                argList.Add(testRootPath);
            }

            ProcessStartInfo psi = new ProcessStartInfo();
            psi.FileName = ws.PythonExePath;
            psi.Arguments = BuildWindowsCommandLine(argList);
            psi.WorkingDirectory = ws.TempRoot;
            psi.UseShellExecute = false;
            psi.CreateNoWindow = true;
            psi.WindowStyle = ProcessWindowStyle.Hidden;
            psi.RedirectStandardInput = true;
            psi.RedirectStandardOutput = true;
            psi.RedirectStandardError = true;
            psi.StandardOutputEncoding = new UTF8Encoding(false);
            psi.StandardErrorEncoding = new UTF8Encoding(false);

            // Clear ambient Python overrides even though -I ignores them, protecting child processes too.
            psi.EnvironmentVariables.Remove("PYTHONHOME");
            psi.EnvironmentVariables.Remove("PYTHONPATH");
            psi.EnvironmentVariables.Remove("PYTHONSTARTUP");
            psi.EnvironmentVariables.Remove("PYTHONUSERBASE");
            psi.EnvironmentVariables["PYTHONDONTWRITEBYTECODE"] = "1";
            psi.EnvironmentVariables["PYTHONUTF8"] = "1";
            psi.EnvironmentVariables["PYTHONIOENCODING"] = "utf-8";

            using (Process proc = new Process())
            {
                proc.StartInfo = psi;
                if (!proc.Start())
                {
                    throw new InvalidOperationException("Failed to start bundled Python runtime.");
                }

                try
                {
                    proc.StandardInput.Close();
                }
                catch
                {
                }

                string stderr = string.Empty;
                Exception stderrEx = null;
                Thread stderrThread = new Thread(delegate()
                {
                    try
                    {
                        stderr = proc.StandardError.ReadToEnd();
                    }
                    catch (Exception ex)
                    {
                        stderrEx = ex;
                    }
                });
                stderrThread.IsBackground = true;
                stderrThread.Start();

                string stdout = proc.StandardOutput.ReadToEnd();
                stderrThread.Join();
                proc.WaitForExit();

                if (stderrEx != null)
                {
                    throw new InvalidOperationException("Failed reading setup backend stderr: " + stderrEx.Message, stderrEx);
                }

                BackendResult result = new BackendResult();
                result.ExitCode = proc.ExitCode;
                result.Stdout = stdout ?? string.Empty;
                result.Stderr = stderr ?? string.Empty;
                return result;
            }
        }

        private static void TryPrepareSelfDeleteCandidate(
            ExtractedWorkspace ws,
            out string candidatePath,
            out string candidateSha256)
        {
            candidatePath = null;
            candidateSha256 = null;

            string runningExe = _runningSetupExePath;
            if (string.IsNullOrEmpty(runningExe) || !File.Exists(runningExe) || IsReparsePoint(runningExe))
            {
                return;
            }

            if (!string.Equals(Path.GetFileName(runningExe), MaintenanceExeName, StringComparison.OrdinalIgnoreCase))
            {
                return;
            }

            BackendResult detectResult;
            try
            {
                detectResult = InvokeBackend(ws, "detect", string.Empty);
            }
            catch (Exception ex)
            {
                WriteLog("Pre-uninstall detect failed (self-delete will not be armed): " + ex.Message);
                return;
            }

            if (detectResult.ExitCode != 0)
            {
                WriteLog("Pre-uninstall detect exited with " + detectResult.ExitCode.ToString(CultureInfo.InvariantCulture) + " (self-delete will not be armed).");
                return;
            }

            string installedDest = ParseDetectedInstalledDest(detectResult.Stdout);
            if (string.IsNullOrEmpty(installedDest))
            {
                return;
            }

            string validatedDest;
            try
            {
                validatedDest = ValidateLocalPath(installedDest, "detected install dest", true);
            }
            catch (Exception ex)
            {
                WriteLog("Pre-uninstall detected dest rejected: " + ex.Message);
                return;
            }

            string expectedMaintenanceExe = Path.GetFullPath(Path.Combine(validatedDest, MaintenanceExeName));
            string runningFull = Path.GetFullPath(runningExe);

            if (!string.Equals(runningFull, expectedMaintenanceExe, StringComparison.OrdinalIgnoreCase))
            {
                return;
            }

            if (IsReparsePoint(expectedMaintenanceExe) || !File.Exists(expectedMaintenanceExe))
            {
                return;
            }

            candidatePath = runningFull;
            candidateSha256 = ComputeFileSha256(runningFull);
        }

        private static string ParseDetectedInstalledDest(string detectStdout)
        {
            if (string.IsNullOrWhiteSpace(detectStdout))
            {
                return null;
            }

            IDictionary<string, object> obj;
            try
            {
                JavaScriptSerializer serializer = CreateJsonSerializer();
                obj = serializer.DeserializeObject(detectStdout.Trim()) as IDictionary<string, object>;
            }
            catch
            {
                return null;
            }

            if (obj == null)
            {
                return null;
            }

            object installedVal;
            if (obj.TryGetValue("installed", out installedVal) && installedVal is bool)
            {
                if (!(bool)installedVal)
                {
                    return null;
                }
            }

            string dest = TryGetNonEmptyString(obj, "dest");
            if (string.IsNullOrEmpty(dest))
            {
                dest = TryGetNonEmptyString(obj, "install_dir");
            }
            if (string.IsNullOrEmpty(dest))
            {
                dest = TryGetNonEmptyString(obj, "install_path");
            }
            if (string.IsNullOrEmpty(dest))
            {
                return null;
            }

            // If detect explicitly reports a maintenance/setup exe path, ensure it agrees with dest\Namedrop-Setup.exe.
            string reportedSetup = TryGetNonEmptyString(obj, "setup_exe");
            if (string.IsNullOrEmpty(reportedSetup))
            {
                reportedSetup = TryGetNonEmptyString(obj, "maintenance_exe");
            }
            if (!string.IsNullOrEmpty(reportedSetup))
            {
                try
                {
                    string expected = Path.GetFullPath(Path.Combine(dest, MaintenanceExeName));
                    string reported = Path.GetFullPath(reportedSetup);
                    if (!string.Equals(expected, reported, StringComparison.OrdinalIgnoreCase))
                    {
                        return null;
                    }
                }
                catch
                {
                    return null;
                }
            }

            return dest;
        }

        private static bool IsJsonReportedError(string stdout)
        {
            if (string.IsNullOrWhiteSpace(stdout))
            {
                return false;
            }

            try
            {
                JavaScriptSerializer serializer = CreateJsonSerializer();
                IDictionary<string, object> obj = serializer.DeserializeObject(stdout) as IDictionary<string, object>;
                if (obj == null)
                {
                    return false;
                }

                object okVal;
                if (obj.TryGetValue("ok", out okVal) && okVal is bool && !(bool)okVal)
                {
                    return true;
                }

                string status = TryGetNonEmptyString(obj, "status");
                if (string.Equals(status, "error", StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            catch
            {
            }

            return false;
        }

        private static string ExtractFailureMessage(BackendResult result)
        {
            string stdout = (result.Stdout ?? string.Empty).Trim();
            string stderr = (result.Stderr ?? string.Empty).Trim();

            if (!string.IsNullOrEmpty(stdout))
            {
                try
                {
                    JavaScriptSerializer serializer = CreateJsonSerializer();
                    IDictionary<string, object> obj = serializer.DeserializeObject(stdout) as IDictionary<string, object>;
                    if (obj != null)
                    {
                        string err = TryGetNonEmptyString(obj, "error");
                        if (!string.IsNullOrEmpty(err))
                        {
                            return err;
                        }
                        string msg = TryGetNonEmptyString(obj, "message");
                        if (!string.IsNullOrEmpty(msg))
                        {
                            return msg;
                        }
                    }
                }
                catch
                {
                }
            }

            if (!string.IsNullOrEmpty(stderr))
            {
                return stderr;
            }
            if (!string.IsNullOrEmpty(stdout))
            {
                return stdout;
            }

            return "Setup backend failed with exit code " + result.ExitCode.ToString(CultureInfo.InvariantCulture) + ".";
        }

        private static void HookProcessExit()
        {
            if (Interlocked.Exchange(ref _processExitHooked, 1) == 0)
            {
                AppDomain.CurrentDomain.ProcessExit += delegate(object sender, EventArgs e)
                {
                    CleanupTempRoot();
                    DispatchPendingSelfDeleteOnce();
                };
            }
        }

        private static void DispatchPendingSelfDeleteOnce()
        {
            string targetPath;
            string targetSha256;
            lock (StateLock)
            {
                targetPath = _pendingSelfDeletePath;
                targetSha256 = _pendingSelfDeleteSha256;
            }

            if (string.IsNullOrEmpty(targetPath) || string.IsNullOrEmpty(targetSha256))
            {
                return;
            }

            if (Interlocked.Exchange(ref _selfDeleteDispatched, 1) != 0)
            {
                return;
            }

            try
            {
                if (!File.Exists(targetPath) || IsReparsePoint(targetPath))
                {
                    return;
                }

                string systemDir = Environment.GetFolderPath(Environment.SpecialFolder.System);
                if (string.IsNullOrEmpty(systemDir))
                {
                    return;
                }

                string powershellExe = Path.Combine(systemDir, @"WindowsPowerShell\v1.0\powershell.exe");
                if (!File.Exists(powershellExe) || IsReparsePoint(powershellExe))
                {
                    return;
                }

                string encodedScript = Convert.ToBase64String(Encoding.Unicode.GetBytes(SelfDeleteScript));

                ProcessStartInfo psi = new ProcessStartInfo();
                psi.FileName = powershellExe;
                psi.Arguments = "-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand " + encodedScript;
                psi.WorkingDirectory = systemDir;
                psi.UseShellExecute = false;
                psi.CreateNoWindow = true;
                psi.WindowStyle = ProcessWindowStyle.Hidden;

                psi.EnvironmentVariables["NAMEDROP_SELF_DELETE_PID"] = Process.GetCurrentProcess().Id.ToString(CultureInfo.InvariantCulture);
                psi.EnvironmentVariables["NAMEDROP_SELF_DELETE_PATH"] = targetPath;
                psi.EnvironmentVariables["NAMEDROP_SELF_DELETE_SHA256"] = targetSha256;

                using (Process helper = Process.Start(psi))
                {
                    // Helper process outlives this process to remove targetPath once our PID exits.
                }
            }
            catch (Exception ex)
            {
                WriteLog("Failed to launch deferred self-deletion helper: " + ex.Message);
            }
        }

        private static void CleanupTempRoot()
        {
            string tempRoot = null;
            lock (ExtractLock)
            {
                if (_workspace != null)
                {
                    tempRoot = _workspace.TempRoot;
                    _workspace = null;
                }
            }

            if (!string.IsNullOrEmpty(tempRoot))
            {
                TryDeleteDirectoryRecursive(tempRoot);
            }
        }

        private static void TryDeleteDirectoryRecursive(string path)
        {
            if (string.IsNullOrEmpty(path) || !Directory.Exists(path) || IsReparsePoint(path))
            {
                return;
            }

            for (int attempt = 0; attempt < 5; attempt++)
            {
                try
                {
                    Directory.Delete(path, true);
                    return;
                }
                catch
                {
                    Thread.Sleep(100);
                }
            }
        }

        private static string CreateSecureTempDirectory()
        {
            string baseTemp = ResolveSafeTempBase();
            int pid = Process.GetCurrentProcess().Id;

            string userSid = null;
            using (WindowsIdentity identity = WindowsIdentity.GetCurrent())
            {
                if (identity != null && identity.User != null)
                {
                    userSid = identity.User.Value;
                }
            }

            string sddl = null;
            if (!string.IsNullOrEmpty(userSid))
            {
                // Protected DACL: FullControl for current user and LocalSystem only (no inheritance).
                sddl = "D:P(A;OICI;FA;;;" + userSid + ")(A;OICI;FA;;;SY)";
            }

            for (int attempt = 0; attempt < 8; attempt++)
            {
                string randomHex = GenerateRandomHex(16);
                string candidate = Path.Combine(
                    baseTemp,
                    string.Format(CultureInfo.InvariantCulture, "namedrop-setup-{0}-{1}", pid, randomHex));

                int win32Error;
                bool created = TryCreateDirectoryExclusiveWithSddl(candidate, sddl, out win32Error);
                if (!created)
                {
                    if (win32Error == ErrorAlreadyExists)
                    {
                        continue;
                    }
                    // Fallback without DACL only if filesystem does not support security descriptors.
                    created = CreateDirectoryW(candidate, IntPtr.Zero);
                    win32Error = Marshal.GetLastWin32Error();
                    if (!created)
                    {
                        if (win32Error == ErrorAlreadyExists)
                        {
                            continue;
                        }
                        throw new IOException(
                            string.Format(
                                CultureInfo.InvariantCulture,
                                "Failed to create secure temporary directory '{0}' (Win32 error {1}).",
                                candidate,
                                win32Error));
                    }
                }

                if (IsReparsePoint(candidate))
                {
                    throw new InvalidOperationException("Refusing temporary directory that is a reparse point: " + candidate);
                }

                return candidate;
            }

            throw new IOException("Failed to allocate a unique temporary extraction directory.");
        }

        private static bool TryCreateDirectoryExclusiveWithSddl(string path, string sddl, out int lastError)
        {
            if (string.IsNullOrEmpty(sddl))
            {
                bool ok = CreateDirectoryW(path, IntPtr.Zero);
                lastError = ok ? 0 : Marshal.GetLastWin32Error();
                return ok;
            }

            IntPtr pSd = IntPtr.Zero;
            try
            {
                if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SddlRevision1, out pSd, IntPtr.Zero))
                {
                    lastError = Marshal.GetLastWin32Error();
                    return false;
                }

                SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
                sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
                sa.lpSecurityDescriptor = pSd;
                sa.bInheritHandle = false;

                bool created = CreateDirectoryW(path, ref sa);
                lastError = created ? 0 : Marshal.GetLastWin32Error();
                return created;
            }
            finally
            {
                if (pSd != IntPtr.Zero)
                {
                    LocalFree(pSd);
                }
            }
        }

        private static string ResolveSafeTempBase()
        {
            string localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            if (!string.IsNullOrEmpty(localAppData))
            {
                string localTemp = Path.Combine(localAppData, "Temp");
                if (Directory.Exists(localTemp) && !IsReparsePoint(localTemp))
                {
                    return Path.GetFullPath(localTemp);
                }
            }

            string fallback = Path.GetTempPath();
            if (string.IsNullOrEmpty(fallback))
            {
                throw new InvalidOperationException("Unable to locate a temporary directory.");
            }
            string full = Path.GetFullPath(fallback);
            if (!Directory.Exists(full) || IsReparsePoint(full))
            {
                throw new InvalidOperationException("Temporary directory is missing or is a reparse point: " + full);
            }
            return full;
        }

        private static void CreateCheckedSubdirectory(string dirPath)
        {
            if (File.Exists(dirPath) || Directory.Exists(dirPath) || IsReparsePoint(dirPath))
            {
                throw new InvalidOperationException("Unexpected existing path: " + dirPath);
            }
            if (!CreateDirectoryW(dirPath, IntPtr.Zero))
            {
                int err = Marshal.GetLastWin32Error();
                throw new IOException("Failed to create directory '" + dirPath + "' (Win32 error " + err.ToString(CultureInfo.InvariantCulture) + ").");
            }
            if (IsReparsePoint(dirPath))
            {
                throw new InvalidOperationException("Created directory is unexpectedly a reparse point: " + dirPath);
            }
        }

        private static void EnsureSubdirectoryChainNoLinks(string rootDir, string[] segments)
        {
            string current = rootDir;
            for (int i = 0; i < segments.Length; i++)
            {
                current = Path.Combine(current, segments[i]);
                uint attrs = GetFileAttributesW(current);
                if (attrs == InvalidFileAttributes)
                {
                    CreateCheckedSubdirectory(current);
                }
                else
                {
                    if ((attrs & FileAttributeReparsePoint) != 0)
                    {
                        throw new InvalidOperationException("Refusing reparse point during extraction: " + current);
                    }
                    if ((attrs & FileAttributeDirectory) == 0)
                    {
                        throw new InvalidOperationException("Expected directory during extraction but found file: " + current);
                    }
                }
            }
        }

        private static string ValidateLocalPath(string raw, string label, bool requireAbsolute)
        {
            if (string.IsNullOrWhiteSpace(raw))
            {
                throw new CliUsageException("Empty path for " + label + ".", ExUsage);
            }

            for (int i = 0; i < raw.Length; i++)
            {
                if (raw[i] < 32)
                {
                    throw new CliUsageException("Control characters are not allowed in " + label + ".", ExUsage);
                }
            }

            if (UrlSchemeRegex.IsMatch(raw))
            {
                throw new CliUsageException("URLs are not permitted for " + label + ".", ExUsage);
            }

            if (raw.StartsWith("\\\\", StringComparison.Ordinal) || raw.StartsWith("//", StringComparison.Ordinal))
            {
                throw new CliUsageException("UNC, device, or extended paths are not permitted for " + label + ".", ExUsage);
            }

            bool hasDrive = raw.Length >= 2 && char.IsLetter(raw[0]) && raw[1] == ':';
            string tail = hasDrive ? raw.Substring(2) : raw;
            if (tail.IndexOf(':') >= 0)
            {
                throw new CliUsageException("Colons or alternate data streams are not permitted in " + label + ".", ExUsage);
            }

            string[] rawParts = raw.Split(new char[] { '\\', '/' }, StringSplitOptions.RemoveEmptyEntries);
            for (int i = 0; i < rawParts.Length; i++)
            {
                if (string.Equals(rawParts[i], "..", StringComparison.Ordinal))
                {
                    throw new CliUsageException("Parent traversal ('..') is not permitted in " + label + ".", ExUsage);
                }
            }

            if (requireAbsolute)
            {
                bool driveAbsolute = raw.Length >= 3 &&
                    char.IsLetter(raw[0]) &&
                    raw[1] == ':' &&
                    (raw[2] == '\\' || raw[2] == '/');
                if (!driveAbsolute)
                {
                    throw new CliUsageException("Explicit absolute local path is required for " + label + ".", ExUsage);
                }
            }

            string fullPath = Path.GetFullPath(raw);
            if (fullPath.Length > 3)
            {
                fullPath = fullPath.TrimEnd('\\', '/');
            }
            CheckNoReparsePointsOnExistingAncestors(fullPath, label);
            return fullPath;
        }

        private static void CheckNoReparsePointsOnExistingAncestors(string fullPath, string label)
        {
            List<string> chain = new List<string>();
            string cursor = fullPath;
            while (!string.IsNullOrEmpty(cursor))
            {
                chain.Add(cursor);
                string parent = Path.GetDirectoryName(cursor);
                if (string.Equals(parent, cursor, StringComparison.OrdinalIgnoreCase))
                {
                    break;
                }
                cursor = parent;
            }

            for (int i = chain.Count - 1; i >= 0; i--)
            {
                string component = chain[i];
                uint attrs = GetFileAttributesW(component);
                if (attrs == InvalidFileAttributes)
                {
                    break;
                }
                if ((attrs & FileAttributeReparsePoint) != 0)
                {
                    throw new CliUsageException("Refusing link or reparse point in " + label + ": " + component, ExUsage);
                }
            }
        }

        private static string[] ValidateSafeZipRelativePath(string relPosix)
        {
            if (string.IsNullOrEmpty(relPosix) ||
                relPosix.StartsWith("/", StringComparison.Ordinal) ||
                relPosix.EndsWith("/", StringComparison.Ordinal) ||
                relPosix.IndexOf('\\') >= 0 ||
                relPosix.IndexOf(':') >= 0)
            {
                throw new InvalidOperationException("Unsafe path in embedded ZIP: " + relPosix);
            }

            for (int i = 0; i < relPosix.Length; i++)
            {
                if (relPosix[i] < 32)
                {
                    throw new InvalidOperationException("Control character in embedded ZIP path: " + relPosix);
                }
            }

            string[] parts = relPosix.Split('/');
            for (int i = 0; i < parts.Length; i++)
            {
                ValidateSingleSafeFileName(parts[i]);
            }
            return parts;
        }

        private static void ValidateSingleSafeFileName(string name)
        {
            if (string.IsNullOrEmpty(name) ||
                string.Equals(name, ".", StringComparison.Ordinal) ||
                string.Equals(name, "..", StringComparison.Ordinal) ||
                name.IndexOf('/') >= 0 ||
                name.IndexOf('\\') >= 0 ||
                name.IndexOf(':') >= 0)
            {
                throw new InvalidOperationException("Unsafe filename: " + name);
            }

            for (int i = 0; i < name.Length; i++)
            {
                if (name[i] < 32)
                {
                    throw new InvalidOperationException("Control character in filename: " + name);
                }
            }

            if (name.EndsWith(".", StringComparison.Ordinal) || name.EndsWith(" ", StringComparison.Ordinal))
            {
                throw new InvalidOperationException("Trailing dot or space not allowed in filename: " + name);
            }

            int dot = name.IndexOf('.');
            string stem = dot >= 0 ? name.Substring(0, dot) : name;
            if (WindowsReservedNames.Contains(stem))
            {
                throw new InvalidOperationException("Reserved Windows device name not allowed: " + name);
            }
        }

        private static string ResolveRunningExecutablePath()
        {
            int capacity = 512;
            while (capacity <= 32768)
            {
                StringBuilder sb = new StringBuilder(capacity);
                uint len = GetModuleFileNameW(IntPtr.Zero, sb, (uint)capacity);
                int err = Marshal.GetLastWin32Error();
                if (len == 0)
                {
                    throw new IOException("GetModuleFileNameW failed (Win32 error " + err.ToString(CultureInfo.InvariantCulture) + ").");
                }
                if (len < (uint)(capacity - 1) && err != ErrorInsufficientBuffer)
                {
                    string raw = sb.ToString(0, (int)len);
                    if (raw.StartsWith(@"\\?\", StringComparison.Ordinal) &&
                        !raw.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase) &&
                        raw.Length >= 6 &&
                        raw[5] == ':')
                    {
                        raw = raw.Substring(4);
                    }
                    return Path.GetFullPath(raw);
                }
                capacity *= 2;
            }

            throw new IOException("Running executable path exceeds maximum supported length.");
        }

        private static void HardenProcessDllSearch()
        {
            try
            {
                SetSearchPathMode(BaseSearchPathEnableSafeSearchMode | BaseSearchPathPermanent);
            }
            catch (EntryPointNotFoundException)
            {
            }

            try
            {
                SetDllDirectoryW(string.Empty);
            }
            catch (EntryPointNotFoundException)
            {
            }

            try
            {
                if (SetDefaultDllDirectories(LoadLibrarySearchSystem32 | LoadLibrarySearchUserDirs))
                {
                    string runtimeDir = RuntimeEnvironment.GetRuntimeDirectory();
                    if (!string.IsNullOrEmpty(runtimeDir) && Directory.Exists(runtimeDir))
                    {
                        AddDllDirectory(runtimeDir);
                        string wpfDir = Path.Combine(runtimeDir, "WPF");
                        if (Directory.Exists(wpfDir))
                        {
                            AddDllDirectory(wpfDir);
                        }
                    }
                }
            }
            catch (EntryPointNotFoundException)
            {
            }
        }

        private static bool IsReparsePoint(string path)
        {
            if (string.IsNullOrEmpty(path))
            {
                return false;
            }
            uint attrs = GetFileAttributesW(path);
            if (attrs == InvalidFileAttributes)
            {
                return false;
            }
            return (attrs & FileAttributeReparsePoint) != 0;
        }

        private static long CopyStreamWithLimit(Stream source, Stream destination, long maxBytes)
        {
            byte[] buffer = new byte[81920];
            long total = 0;
            int read;
            while ((read = source.Read(buffer, 0, buffer.Length)) > 0)
            {
                total += read;
                if (total > maxBytes)
                {
                    throw new InvalidOperationException("Payload stream exceeds maximum safety limit.");
                }
                destination.Write(buffer, 0, read);
            }
            return total;
        }

        private static string ComputeBytesSha256(byte[] data)
        {
            using (SHA256 sha = SHA256.Create())
            {
                return BytesToLowerHex(sha.ComputeHash(data));
            }
        }

        private static string ComputeFileSha256(string path)
        {
            using (FileStream fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read))
            using (SHA256 sha = SHA256.Create())
            {
                return BytesToLowerHex(sha.ComputeHash(fs));
            }
        }

        private static string BytesToLowerHex(byte[] bytes)
        {
            char[] chars = new char[bytes.Length * 2];
            const string hex = "0123456789abcdef";
            for (int i = 0; i < bytes.Length; i++)
            {
                byte b = bytes[i];
                chars[i * 2] = hex[b >> 4];
                chars[i * 2 + 1] = hex[b & 0x0F];
            }
            return new string(chars);
        }

        private static bool FixedTimeHexEquals(string a, string b)
        {
            if (a == null || b == null || a.Length != b.Length)
            {
                return false;
            }
            int diff = 0;
            for (int i = 0; i < a.Length; i++)
            {
                diff |= a[i] ^ b[i];
            }
            return diff == 0;
        }

        private static string GenerateRandomHex(int byteCount)
        {
            byte[] bytes = new byte[byteCount];
            using (RNGCryptoServiceProvider rng = new RNGCryptoServiceProvider())
            {
                rng.GetBytes(bytes);
            }
            return BytesToLowerHex(bytes);
        }

        private static string BuildWindowsCommandLine(List<string> args)
        {
            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < args.Count; i++)
            {
                if (i > 0)
                {
                    sb.Append(' ');
                }
                sb.Append(QuoteWindowsArg(args[i]));
            }
            return sb.ToString();
        }

        private static string QuoteWindowsArg(string arg)
        {
            if (arg == null)
            {
                return "\"\"";
            }
            if (arg.Length == 0)
            {
                return "\"\"";
            }

            bool needsQuotes = false;
            for (int i = 0; i < arg.Length; i++)
            {
                char c = arg[i];
                if (c == ' ' || c == '\t' || c == '\n' || c == '\v' || c == '"')
                {
                    needsQuotes = true;
                    break;
                }
            }
            if (!needsQuotes)
            {
                return arg;
            }

            StringBuilder sb = new StringBuilder();
            sb.Append('"');
            int backslashes = 0;
            for (int i = 0; i < arg.Length; i++)
            {
                char c = arg[i];
                if (c == '\\')
                {
                    backslashes++;
                }
                else if (c == '"')
                {
                    sb.Append('\\', backslashes * 2 + 1);
                    sb.Append('"');
                    backslashes = 0;
                }
                else
                {
                    if (backslashes > 0)
                    {
                        sb.Append('\\', backslashes);
                        backslashes = 0;
                    }
                    sb.Append(c);
                }
            }
            if (backslashes > 0)
            {
                sb.Append('\\', backslashes * 2);
            }
            sb.Append('"');
            return sb.ToString();
        }

        private static JavaScriptSerializer CreateJsonSerializer()
        {
            JavaScriptSerializer serializer = new JavaScriptSerializer();
            serializer.MaxJsonLength = 16 * 1024 * 1024;
            serializer.RecursionLimit = 32;
            return serializer;
        }

        private static string ReadRequiredString(IDictionary<string, object> obj, string key)
        {
            object value;
            if (!obj.TryGetValue(key, out value) || !(value is string) || string.IsNullOrEmpty((string)value))
            {
                throw new InvalidOperationException("Embedded manifest missing required string field: " + key);
            }
            return (string)value;
        }

        private static string ReadRequiredSha256(IDictionary<string, object> obj, string key)
        {
            string value = ReadRequiredString(obj, key).ToLowerInvariant();
            if (!Sha256Regex.IsMatch(value))
            {
                throw new InvalidOperationException("Embedded manifest has invalid SHA-256 for field: " + key);
            }
            return value;
        }

        private static int ReadRequiredInt(IDictionary<string, object> obj, string key)
        {
            object value;
            if (!obj.TryGetValue(key, out value) || !(value is int))
            {
                throw new InvalidOperationException("Embedded manifest missing required integer field: " + key);
            }
            return (int)value;
        }

        private static bool ReadRequiredBool(IDictionary<string, object> obj, string key)
        {
            object value;
            if (!obj.TryGetValue(key, out value) || !(value is bool))
            {
                throw new InvalidOperationException("Embedded manifest missing required boolean field: " + key);
            }
            return (bool)value;
        }

        private static IDictionary<string, object> ReadRequiredObject(IDictionary<string, object> obj, string key)
        {
            object value;
            IDictionary<string, object> nested = obj.TryGetValue(key, out value) ? value as IDictionary<string, object> : null;
            if (nested == null)
            {
                throw new InvalidOperationException("Embedded manifest missing required object field: " + key);
            }
            return nested;
        }

        private static IEnumerable ReadRequiredArray(IDictionary<string, object> obj, string key)
        {
            object value;
            if (!obj.TryGetValue(key, out value) || value == null || value is string)
            {
                throw new InvalidOperationException("Embedded manifest missing required array field: " + key);
            }
            IEnumerable arr = value as IEnumerable;
            if (arr == null)
            {
                throw new InvalidOperationException("Embedded manifest missing required array field: " + key);
            }
            return arr;
        }

        private static string TryGetNonEmptyString(IDictionary<string, object> obj, string key)
        {
            object value;
            if (obj.TryGetValue(key, out value))
            {
                string s = value as string;
                if (!string.IsNullOrWhiteSpace(s))
                {
                    return s;
                }
            }
            return null;
        }

        private static void ReportFatalError(string message)
        {
            WriteLog("ERROR: " + message);
            try
            {
                Console.Error.WriteLine(message);
            }
            catch
            {
            }
        }

        private static void WriteLog(string message)
        {
            string logPath;
            lock (StateLock)
            {
                logPath = _logFilePath;
            }
            if (string.IsNullOrEmpty(logPath))
            {
                return;
            }

            lock (LogLock)
            {
                try
                {
                    CheckNoReparsePointsOnExistingAncestors(logPath, "--log");
                    string parent = Path.GetDirectoryName(logPath);
                    if (!string.IsNullOrEmpty(parent) && !Directory.Exists(parent))
                    {
                        Directory.CreateDirectory(parent);
                    }
                    if (IsReparsePoint(logPath))
                    {
                        return;
                    }
                    string line = string.Format(
                        CultureInfo.InvariantCulture,
                        "[{0}] {1}{2}",
                        DateTime.UtcNow.ToString("yyyy-MM-ddTHH:mm:ss.fffZ", CultureInfo.InvariantCulture),
                        message ?? string.Empty,
                        Environment.NewLine);
                    using (FileStream fs = new FileStream(logPath, FileMode.Append, FileAccess.Write, FileShare.Read))
                    using (StreamWriter writer = new StreamWriter(fs, new UTF8Encoding(false)))
                    {
                        writer.Write(line);
                    }
                }
                catch
                {
                }
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct SECURITY_ATTRIBUTES
        {
            public int nLength;
            public IntPtr lpSecurityDescriptor;
            [MarshalAs(UnmanagedType.Bool)]
            public bool bInheritHandle;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetDllDirectoryW(string lpPathName);

        [DllImport("kernel32.dll", SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetDefaultDllDirectories(uint DirectoryFlags);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        private static extern IntPtr AddDllDirectory(string NewDirectory);

        [DllImport("kernel32.dll", SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetSearchPathMode(uint Flags);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        private static extern uint GetModuleFileNameW(IntPtr hModule, StringBuilder lpFilename, uint nSize);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        private static extern uint GetFileAttributesW(string lpFileName);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CreateDirectoryW(string lpPathName, ref SECURITY_ATTRIBUTES lpSecurityAttributes);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CreateDirectoryW(string lpPathName, IntPtr lpSecurityAttributes);

        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string StringSecurityDescriptor,
            uint StringSDRevision,
            out IntPtr SecurityDescriptor,
            IntPtr SecurityDescriptorSize);

        [DllImport("kernel32.dll", SetLastError = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        private static extern IntPtr LocalFree(IntPtr hMem);

        private sealed class ParsedOptions
        {
            public bool Silent;
            public bool ShowHelp;
            public string Action;
            public string Hosts = string.Empty;
            public string LogFile;
            public string TestRoot;
        }

        private sealed class PayloadManifest
        {
            public string Version;
            public string ArchiveName;
            public string SidecarName;
            public string RuntimeResourceName;
            public string RuntimeZipSha256;
            public string PythonExeSha256;
            public List<PayloadFileEntry> Files;
        }

        private sealed class PayloadFileEntry
        {
            public string Name;
            public string ResourceName;
            public bool Compressed;
            public string ResourceSha256;
            public string Sha256;
        }

        private sealed class ExtractedWorkspace
        {
            public string TempRoot;
            public string PythonExePath;
            public string BackendPyPath;
            public string HostsPyPath;
            public string InstallWindowsPyPath;
            public string ArchivePath;
            public string SidecarPath;
            public Dictionary<string, string> ExpectedFileHashes;
        }

        private sealed class BackendResult
        {
            public int ExitCode;
            public string Stdout;
            public string Stderr;
        }

        private sealed class CliUsageException : Exception
        {
            public readonly int ExitCode;

            public CliUsageException(string message, int exitCode)
                : base(message)
            {
                ExitCode = exitCode;
            }
        }

        private sealed class SetupBackendException : Exception
        {
            public readonly int ExitCode;

            public SetupBackendException(string message, int exitCode)
                : base(message)
            {
                ExitCode = exitCode;
            }
        }
    }
}
