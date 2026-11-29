param(
    [string]$Environment
)

function Resolve-Target {
    param([string]$Name)
    Write-Output "target: $Name"
}

function Publish-Artifact {
    $stamp = Get-Date -Format 'yyyyMMdd'
    Write-Output "publishing $stamp"
    Resolve-Target -Name $Environment
}

enum ReleaseStage { Canary; Stable }

class DeployPlan {
    [string]$Stage

    [void] Render() {
        Write-Output "stage: $($this.Stage)"
    }
}

Publish-Artifact
