use super::{HOOK_EVENTS, HookScript};
use crate::{AgentRuntime, mux::MuxKind};
use serde_json::json;
use std::path::Path;

pub(super) const HOOK_SCRIPT_FILE: &str = "scripts/user-prompt-submit.ps1";
pub(super) const STOP_SCRIPT_FILE: &str = "scripts/stop.ps1";
pub(super) const SESSION_START_SCRIPT_FILE: &str = "scripts/session-start.ps1";
pub(super) const SUBAGENT_SCRIPT_FILE: &str = "scripts/subagent.ps1";

pub(super) fn script_file(script: HookScript) -> &'static str {
    match script {
        HookScript::Prompt => HOOK_SCRIPT_FILE,
        HookScript::Session => SESSION_START_SCRIPT_FILE,
        HookScript::Subagent => SUBAGENT_SCRIPT_FILE,
        HookScript::Stop => STOP_SCRIPT_FILE,
    }
}

pub(super) fn render(
    script: HookScript,
    runtime: AgentRuntime,
    executable: &Path,
    state: &Path,
    hosts: crate::installed_runtime::packages::Hosts,
) -> Result<String, String> {
    match script {
        HookScript::Prompt => prompt_script(runtime, executable, state),
        HookScript::Session => session_start_script(runtime, executable, state, hosts.hc),
        HookScript::Subagent => subagent_script(runtime, executable, state),
        HookScript::Stop => stop_script(executable, state),
    }
}

/// The exact line a Windows SessionStart wrapper embeds for its state directory.
pub(super) fn baked_state_marker(state: &str) -> String {
    format!("$stateDirectory = {}\n", ps_string(state))
}

/// Whether a Windows hook wrapper sets `NAMEDROP_HOOK_RUNTIME`.
pub(super) fn wrapper_sets_runtime(wrapper: &str) -> bool {
    wrapper.contains(&format!(
        "EnvironmentVariables['{}'] =",
        crate::mux::home::HOOK_RUNTIME
    ))
}

/// Quotes one argument for Windows `CreateProcessW` / `CommandLineToArgvW`
/// parsing (`ProcessStartInfo.Arguments` with `UseShellExecute = false`).
pub(super) fn windows_quote_arg(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                quoted.push('\\');
            }
            quoted.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                quoted.push('\\');
            }
            quoted.push(ch);
            backslashes = 0;
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// Renders a PowerShell string expression using only printable ASCII bytes.
/// Printable ASCII stays inside single quotes (`'` doubled to `''`), so
/// PowerShell performs zero variable expansion, escaping, or globbing, and
/// non-ASCII / control characters use UTF-16 `[char]0xXXXX` concatenations so
/// Windows PowerShell 5.1 reads the `.ps1` identically regardless of the
/// system ANSI code page and without needing a UTF-8 BOM.
pub(super) fn ps_string(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut ascii = String::new();
    for ch in value.chars() {
        let code = ch as u32;
        if (0x20..=0x7E).contains(&code) {
            if ch == '\'' {
                ascii.push_str("''");
            } else {
                ascii.push(ch);
            }
        } else {
            if !ascii.is_empty() {
                parts.push(format!("'{ascii}'"));
                ascii.clear();
            }
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                parts.push(format!("[char]0x{unit:04X}"));
            }
        }
    }
    if !ascii.is_empty() {
        parts.push(format!("'{ascii}'"));
    }
    if parts.len() == 1 {
        parts.pop().expect("one part")
    } else {
        format!("({})", parts.join("+"))
    }
}

/// Renders a PowerShell string expression safe inside double quotes across
/// Windows PowerShell 5.1, PowerShell 7, `cmd.exe`, and Git Bash `sh`/`bash`.
/// No `$`, `%`, `` ` ``, `\`, `"`, `!`, `;`, `|`, `<`, `>`, or non-ASCII byte
/// appears anywhere in the output.
fn ps_cross_shell_literal(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let normalized = {
        let bytes = value.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            value.replace('\\', "/")
        } else {
            value.to_owned()
        }
    };
    let mut parts: Vec<String> = Vec::new();
    let mut safe = String::new();
    for ch in normalized.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '.' | '_' | ':' | '/' | '-') {
            safe.push(ch);
        } else {
            if !safe.is_empty() {
                parts.push(format!("'{safe}'"));
                safe.clear();
            }
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                parts.push(format!("[char]0x{unit:04X}"));
            }
        }
    }
    if !safe.is_empty() {
        parts.push(format!("'{safe}'"));
    }
    if parts.len() == 1 {
        parts.pop().expect("one part")
    } else {
        format!("({})", parts.join("+"))
    }
}

pub(super) fn hooks_manifest(package_directory: &Path) -> Result<String, String> {
    let fallback = package_directory.to_str().ok_or_else(|| {
        format!(
            "the Agent Integration hook path is not valid UTF-8: {}",
            package_directory.display()
        )
    })?;
    let fallback_expr = ps_cross_shell_literal(fallback);
    let launch = |script: &str| -> String {
        format!(
            "powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"& ([Management.Automation.WildcardPattern]::Escape([IO.Path]::Combine((@([Environment]::GetEnvironmentVariable('PLUGIN_ROOT'),[Environment]::GetEnvironmentVariable('CLAUDE_PLUGIN_ROOT'),{fallback_expr})-match'.')[0],'{script}')))\""
        )
    };
    let mut hooks = serde_json::Map::new();
    for (event, script, silent) in HOOK_EVENTS {
        // Unix gives the Stop hook 1 second. Starting PowerShell alone takes
        // about half of that here, and a hook that runs over is canceled, which
        // can lose the turn's final answer. The front end still ends itself
        // after 250 ms.
        let mut command = json!({
            "type": "command",
            "command": launch(script_file(script)),
            "timeout": if silent || matches!(script, HookScript::Stop) { 5 } else { 10 }
        });
        if silent {
            command["async"] = json!(true);
        }
        hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("hook array")
            .push(json!({"hooks": [command]}));
    }
    Ok(format!("{}\n", json!({ "hooks": hooks })))
}

fn process_preamble(
    executable: &str,
    state: &str,
    arguments: &str,
    env_assignments: &str,
) -> String {
    format!(
        concat!(
            "$ErrorActionPreference = 'Stop'\n",
            "try {{\n",
            "  $executable = {executable}\n",
            "  if (-not $executable.EndsWith('.exe', [System.StringComparison]::OrdinalIgnoreCase) -and -not $executable.EndsWith('.com', [System.StringComparison]::OrdinalIgnoreCase) -and [System.IO.File]::Exists($executable + '.exe')) {{\n",
            "    $executable = $executable + '.exe'\n",
            "  }}\n",
            "  $stateDirectory = {state}\n",
            "  $psi = New-Object System.Diagnostics.ProcessStartInfo\n",
            "  $psi.FileName = $executable\n",
            "  $psi.Arguments = {arguments}\n",
            "  $psi.UseShellExecute = $false\n",
            "  $psi.RedirectStandardInput = $false\n",
            "  $psi.RedirectStandardOutput = $true\n",
            "  $psi.RedirectStandardError = $true\n",
            "  $psi.CreateNoWindow = $true\n",
            "{env_assignments}",
            "  $process = [System.Diagnostics.Process]::Start($psi)\n",
            "  if ($null -eq $process) {{ exit 0 }}\n",
            "  $stderrTask = $process.StandardError.ReadToEndAsync()\n",
            "  $stdoutBuffer = New-Object System.IO.MemoryStream\n",
            "  $process.StandardOutput.BaseStream.CopyTo($stdoutBuffer)\n",
            "  $process.WaitForExit()\n",
            "  $null = $stderrTask.GetAwaiter().GetResult()\n",
        ),
        executable = ps_string(executable),
        state = ps_string(state),
        arguments = ps_string(arguments),
        env_assignments = env_assignments,
    )
}

fn emit_stdout_bytes_block() -> &'static str {
    concat!(
        "  $stdout = [Console]::OpenStandardOutput()\n",
        "  $stdout.Write($stdoutBytes, 0, $stdoutBytes.Length)\n",
        "  $stdout.Flush()\n",
        "  exit 0\n",
    )
}

fn subagent_script(
    runtime: AgentRuntime,
    executable: &Path,
    state: &Path,
) -> Result<String, String> {
    let executable = executable
        .to_str()
        .ok_or("subagent hook executable path is not valid UTF-8")?;
    let state = state
        .to_str()
        .ok_or("subagent hook state path is not valid UTF-8")?;
    let arguments = format!(
        "hook subagent --runtime {} --state-directory {}",
        runtime.as_str(),
        windows_quote_arg(state)
    );
    Ok(format!(
        "{}  exit 0\n}} catch {{\n  exit 0\n}}\n",
        process_preamble(executable, state, &arguments, "")
    ))
}

fn stop_script(executable: &Path, state: &Path) -> Result<String, String> {
    let executable = executable
        .to_str()
        .ok_or("hook executable path is not UTF-8")?;
    let state = state.to_str().ok_or("hook state path is not UTF-8")?;
    let arguments = format!("hook stop --state-directory {}", windows_quote_arg(state));
    let env_assignments = concat!(
        "  $psi.EnvironmentVariables['NAMEDROP_HERDR_TIMEOUT_MS'] = '250'\n",
        "  $psi.EnvironmentVariables['NAMEDROP_REX_TIMEOUT_MS'] = '250'\n",
    );
    Ok(format!(
        "{}  exit 0\n}} catch {{\n  exit 0\n}}\n",
        process_preamble(executable, state, &arguments, env_assignments)
    ))
}

fn prompt_script(
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
) -> Result<String, String> {
    let executable = executable.to_str().ok_or_else(|| {
        format!(
            "collaboration executable path is not valid UTF-8: {}",
            executable.display()
        )
    })?;
    let state_directory = state_directory.to_str().ok_or_else(|| {
        format!(
            "collaboration state directory path is not valid UTF-8: {}",
            state_directory.display()
        )
    })?;
    let arguments = format!(
        "hook user-prompt-submit --state-directory {}",
        windows_quote_arg(state_directory)
    );
    let env_assignments = format!(
        "  $psi.EnvironmentVariables['{}'] = '{}'\n",
        crate::mux::home::HOOK_RUNTIME,
        runtime.as_str()
    );
    let mut exact =
        vec![r#"{"decision":"block","reason":"Collaboration message sent."}"#.to_owned()];
    for output in crate::hook::failed_handoff_hook_outputs() {
        exact.push(output.to_string());
    }
    let exact_checks = exact
        .iter()
        .map(|literal| {
            format!(
                "  if ([System.String]::Equals($output, {}, [System.StringComparison]::Ordinal)) {{\n{}  }}\n",
                ps_string(literal),
                emit_stdout_bytes_block()
            )
        })
        .collect::<String>();
    let mut markers = vec![crate::persona::ROSTER_MARKER];
    if runtime == AgentRuntime::ClaudeCode {
        markers.push(crate::hook::DELIVERY_MARKER);
    }
    let marker_checks = markers
        .into_iter()
        .map(|marker| forward_marked_context("UserPromptSubmit", marker))
        .collect::<String>();
    Ok(format!(
        concat!(
            "{preamble}",
            "  if ($process.ExitCode -ne 0) {{ exit 0 }}\n",
            "  $stdoutBytes = $stdoutBuffer.ToArray()\n",
            "  if ($stdoutBytes.Length -eq 0) {{ exit 0 }}\n",
            "  $utf8 = New-Object System.Text.UTF8Encoding($false, $true)\n",
            "  $output = $utf8.GetString($stdoutBytes)\n",
            "{exact_checks}",
            "{marker_checks}",
            "  exit 0\n",
            "}} catch {{\n",
            "  exit 0\n",
            "}}\n",
        ),
        preamble = process_preamble(executable, state_directory, &arguments, &env_assignments),
        exact_checks = exact_checks,
        marker_checks = marker_checks,
    ))
}

fn forward_marked_context(event: &str, marker: &str) -> String {
    let (opening, closing) = crate::hook::context_bounds(event, marker);
    format!(
        concat!(
            "  $open = {opening}\n",
            "  $close = {closing}\n",
            "  if ($output.Length -ge ($open.Length + $close.Length) -and $output.StartsWith($open, [System.StringComparison]::Ordinal) -and $output.EndsWith($close, [System.StringComparison]::Ordinal)) {{\n",
            "{emit}",
            "  }}\n",
        ),
        opening = ps_string(&opening),
        closing = ps_string(&closing),
        emit = emit_stdout_bytes_block(),
    )
}

fn session_start_script(
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    hc: bool,
) -> Result<String, String> {
    let executable = executable.to_str().ok_or_else(|| {
        format!(
            "collaboration executable path is not valid UTF-8: {}",
            executable.display()
        )
    })?;
    let state_directory = state_directory.to_str().ok_or_else(|| {
        format!(
            "collaboration state directory path is not valid UTF-8: {}",
            state_directory.display()
        )
    })?;
    let arguments = format!(
        "hook session-start --state-directory {}",
        windows_quote_arg(state_directory)
    );
    let env_assignments = format!(
        "  $psi.EnvironmentVariables['{}'] = '{}'\n",
        crate::mux::home::HOOK_RUNTIME,
        runtime.as_str()
    );
    let mut kinds = vec![MuxKind::Herdr, MuxKind::Rex];
    if hc {
        kinds.push(MuxKind::Hc);
    }
    let app_server_checks = if runtime == AgentRuntime::Codex {
        kinds
            .iter()
            .map(|&kind| {
                format!(
                    "  if ([System.String]::Equals($output, {}, [System.StringComparison]::Ordinal)) {{\n{}  }}\n",
                    ps_string(&crate::hook::codex_app_server_hook_output(kind).to_string()),
                    emit_stdout_bytes_block()
                )
            })
            .collect::<String>()
    } else {
        String::new()
    };
    let policy_check = forward_marked_context("SessionStart", crate::persona::POLICY_MARKER);
    let update_check = forward_update_notice(runtime, &kinds);
    Ok(format!(
        concat!(
            "{preamble}",
            "  if ($process.ExitCode -ne 0) {{ exit 0 }}\n",
            "  $stdoutBytes = $stdoutBuffer.ToArray()\n",
            "  if ($stdoutBytes.Length -eq 0) {{ exit 0 }}\n",
            "  $utf8 = New-Object System.Text.UTF8Encoding($false, $true)\n",
            "  $output = $utf8.GetString($stdoutBytes)\n",
            "{app_server_checks}",
            "{policy_check}",
            "{update_check}",
            "  exit 0\n",
            "}} catch {{\n",
            "  exit 0\n",
            "}}\n",
        ),
        preamble = process_preamble(executable, state_directory, &arguments, &env_assignments),
        app_server_checks = app_server_checks,
        policy_check = policy_check,
        update_check = update_check,
    ))
}

fn forward_update_notice(runtime: AgentRuntime, kinds: &[MuxKind]) -> String {
    let (policy_start, policy_end) =
        crate::hook::context_bounds("SessionStart", crate::persona::POLICY_MARKER);
    let policy_end = policy_end
        .strip_suffix('}')
        .expect("hook output is an object");
    let message_start = "\"systemMessage\":\"Namedrop ";
    let mut direct_prefixes = vec![format!("{{{message_start}")];
    if runtime == AgentRuntime::Codex {
        for &kind in kinds {
            let notice = crate::hook::codex_app_server_hook_output(kind).to_string();
            let start = notice
                .strip_suffix("\"}")
                .expect("notice ends with systemMessage");
            direct_prefixes.push(format!("{start}\\nNamedrop "));
        }
    }
    let prefix_array = direct_prefixes
        .iter()
        .map(|prefix| ps_string(prefix))
        .collect::<Vec<_>>()
        .join(", ");
    let policy_join = format!("{policy_end},{message_start}");
    let managed_end = format!("). Update: {}\"}}", crate::update_check::UPDATE_COMMAND);
    let standalone_dl_marker = "). Update: download Namedrop ";
    let standalone_end = " and run python scripts/update_windows.py --dest $PWD\"}";
    let version_middle = " is available (you have ";
    format!(
        concat!(
            "  function Test-ValidVersion([string]$value) {{\n",
            "    if ($null -eq $value -or $value.Length -eq 0 -or $value.Length -gt 32) {{ return $false }}\n",
            "    $core = $value\n",
            "    $serial = $null\n",
            "    $expIdx = $value.IndexOf('-exp.', [System.StringComparison]::Ordinal)\n",
            "    if ($expIdx -ge 0) {{\n",
            "      $core = $value.Substring(0, $expIdx)\n",
            "      $serial = $value.Substring($expIdx + 5)\n",
            "      if ($serial.Length -eq 0) {{ return $false }}\n",
            "    }}\n",
            "    $parts = $core.Split('.')\n",
            "    if ($parts.Length -ne 3) {{ return $false }}\n",
            "    $all = if ($null -ne $serial) {{ @($parts[0], $parts[1], $parts[2], $serial) }} else {{ $parts }}\n",
            "    foreach ($part in $all) {{\n",
            "      if ($part.Length -eq 0 -or $part.Length -gt 20) {{ return $false }}\n",
            "      if ($part.Length -gt 1 -and $part[0] -eq '0') {{ return $false }}\n",
            "      for ($i = 0; $i -lt $part.Length; $i++) {{\n",
            "        $code = [int]$part[$i]\n",
            "        if ($code -lt 48 -or $code -gt 57) {{ return $false }}\n",
            "      }}\n",
            "      [uint64]$parsed = 0\n",
            "      if (-not [uint64]::TryParse($part, [System.Globalization.NumberStyles]::None, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$parsed)) {{ return $false }}\n",
            "    }}\n",
            "    return $true\n",
            "  }}\n",
            "  $tail = $null\n",
            "  foreach ($head in @({prefix_array})) {{\n",
            "    if ($output.StartsWith($head, [System.StringComparison]::Ordinal)) {{\n",
            "      $tail = $output.Substring($head.Length)\n",
            "      break\n",
            "    }}\n",
            "  }}\n",
            "  if ($null -eq $tail) {{\n",
            "    $policyStart = {policy_start}\n",
            "    $policyJoin = {policy_join}\n",
            "    if ($output.StartsWith($policyStart, [System.StringComparison]::Ordinal)) {{\n",
            "      $joinIdx = $output.IndexOf($policyJoin, $policyStart.Length, [System.StringComparison]::Ordinal)\n",
            "      if ($joinIdx -ge $policyStart.Length) {{\n",
            "        $tail = $output.Substring($joinIdx + $policyJoin.Length)\n",
            "      }}\n",
            "    }}\n",
            "  }}\n",
            "  if ($null -ne $tail) {{\n",
            "    $versionMiddle = {version_middle}\n",
            "    $managedEnd = {managed_end}\n",
            "    $standaloneDl = {standalone_dl}\n",
            "    $standaloneEnd = {standalone_end}\n",
            "    $versions = $null\n",
            "    $download = $null\n",
            "    if ($tail.EndsWith($managedEnd, [System.StringComparison]::Ordinal)) {{\n",
            "      $versions = $tail.Substring(0, $tail.Length - $managedEnd.Length)\n",
            "      $sepIdx = $versions.IndexOf($versionMiddle, [System.StringComparison]::Ordinal)\n",
            "      if ($sepIdx -gt 0) {{\n",
            "        $download = $versions.Substring(0, $sepIdx)\n",
            "      }}\n",
            "    }} elseif ($tail.EndsWith($standaloneEnd, [System.StringComparison]::Ordinal)) {{\n",
            "      $body = $tail.Substring(0, $tail.Length - $standaloneEnd.Length)\n",
            "      $dlIdx = $body.IndexOf($standaloneDl, [System.StringComparison]::Ordinal)\n",
            "      if ($dlIdx -gt 0) {{\n",
            "        $versions = $body.Substring(0, $dlIdx)\n",
            "        $download = $body.Substring($dlIdx + $standaloneDl.Length)\n",
            "      }}\n",
            "    }}\n",
            "    if ($null -ne $versions -and $null -ne $download) {{\n",
            "      $sepIdx = $versions.IndexOf($versionMiddle, [System.StringComparison]::Ordinal)\n",
            "      if ($sepIdx -gt 0) {{\n",
            "        $available = $versions.Substring(0, $sepIdx)\n",
            "        $installed = $versions.Substring($sepIdx + $versionMiddle.Length)\n",
            "        if ((Test-ValidVersion $available) -and (Test-ValidVersion $installed) -and [System.String]::Equals($download, $available, [System.StringComparison]::Ordinal)) {{\n",
            "{emit}",
            "        }}\n",
            "      }}\n",
            "    }}\n",
            "  }}\n",
        ),
        prefix_array = prefix_array,
        policy_start = ps_string(&policy_start),
        policy_join = ps_string(&policy_join),
        version_middle = ps_string(version_middle),
        managed_end = ps_string(&managed_end),
        standalone_dl = ps_string(standalone_dl_marker),
        standalone_end = ps_string(standalone_end),
        emit = emit_stdout_bytes_block(),
    )
}
