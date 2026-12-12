# Administrator deployment helper. Explicitly list every browser/CEF executable
# path (including separately named subprocess binaries). Reapply after relocation.
param([Parameter(Mandatory=$true)][string[]]$Programs)
$ErrorActionPreference = 'Stop'
foreach ($Program in $Programs) {
    $Resolved = (Resolve-Path -LiteralPath $Program).Path
    foreach ($Protocol in @('TCP', 'UDP')) {
        $Name = "Ioncore egress $Protocol $Resolved"
        if (Get-NetFirewallRule -DisplayName $Name -ErrorAction SilentlyContinue) { continue }
        New-NetFirewallRule -DisplayName $Name `
            -Direction Outbound -Action Block -Enabled True -Profile Any `
            -Program $Resolved -Protocol $Protocol `
            -RemotePort @('53','3478','5349','19302-19309') | Out-Null
    }
}
