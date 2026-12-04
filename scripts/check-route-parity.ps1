param(
    [switch]$Strict
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
$parityDir = Join-Path $repoRoot "parity"
New-Item -ItemType Directory -Force -Path $parityDir | Out-Null

function Normalize-RoutePath {
    param([string]$RawPath)
    $p = $RawPath.Trim()
    if (-not $p.StartsWith("/")) { $p = "/$p" }
    $p = $p -replace "/{2,}", "/"
    # Chuan hoa Express :param -> {param}
    $p = [regex]::Replace($p, ":([A-Za-z0-9_]+)", '{$1}')
    if ($p.Length -gt 1 -and $p.EndsWith("/")) {
        $p = $p.TrimEnd("/")
    }
    return $p
}

function Join-MountAndSubpath {
    param([string]$Prefix, [string]$Subpath)
    $cleanSub = $Subpath.Trim()
    if ($cleanSub -eq "/" -or $cleanSub -eq "") {
        return Normalize-RoutePath $Prefix
    }
    if (-not $cleanSub.StartsWith("/")) { $cleanSub = "/$cleanSub" }
    return Normalize-RoutePath "$Prefix$cleanSub"
}

# ---- 1. Trich xuat route Node.js -----------------------------------------
$nodeIndexPath = Join-Path $repoRoot "services/api/src/index.ts"
$nodeIndexContent = Get-Content -Raw -Path $nodeIndexPath

$nodeMounts = @{}
$useMatches = [regex]::Matches($nodeIndexContent, 'app\.use\(\s*"([^"]+)"[^;]*?,\s*([A-Za-z0-9_]+Router)\s*\)')
foreach ($m in $useMatches) {
    $prefix = $m.Groups[1].Value
    $routerVar = $m.Groups[2].Value
    if (-not $nodeMounts.ContainsKey($routerVar)) {
        $nodeMounts[$routerVar] = New-Object System.Collections.Generic.List[string]
    }
    if (-not $nodeMounts[$routerVar].Contains($prefix)) {
        $nodeMounts[$routerVar].Add($prefix)
    }
}

$nodeRoutes = New-Object System.Collections.Generic.HashSet[string]
$appDirectMatches = [regex]::Matches($nodeIndexContent, 'app\.(get|post|put|patch|delete)\(\s*"([^"]+)"')
foreach ($m in $appDirectMatches) {
    $method = $m.Groups[1].Value.ToUpperInvariant()
    $path = Normalize-RoutePath $m.Groups[2].Value
    [void]$nodeRoutes.Add("$method $path")
}

$nodeRouteFiles = Get-ChildItem -Path (Join-Path $repoRoot "services/api/src/routes") -Filter "*.ts"
foreach ($file in $nodeRouteFiles) {
    $content = Get-Content -Raw -Path $file.FullName
    $routerMatches = [regex]::Matches($content, '([A-Za-z0-9_]+Router)\.(get|post|put|patch|delete|all)\(\s*(\[[^\]]+\]|"[^"]+")')
    foreach ($rm in $routerMatches) {
        $routerVar = $rm.Groups[1].Value
        $rawMethod = $rm.Groups[2].Value.ToUpperInvariant()
        $methods = if ($rawMethod -eq "ALL") { @("GET", "POST") } else { @($rawMethod) }
        $rawPathExpr = $rm.Groups[3].Value
        $subpaths = [regex]::Matches($rawPathExpr, '"([^"]+)"') | ForEach-Object { $_.Groups[1].Value }

        $prefixes = if ($nodeMounts.ContainsKey($routerVar)) { $nodeMounts[$routerVar] } else { @("") }
        foreach ($prefix in $prefixes) {
            foreach ($sub in $subpaths) {
                $fullPath = Join-MountAndSubpath -Prefix $prefix -Subpath $sub
                foreach ($method in $methods) {
                    [void]$nodeRoutes.Add("$method $fullPath")
                }
            }
        }
    }
}

# ---- 2. Trich xuat route Rust (Axum) -------------------------------------
$rustLibPath = Join-Path $repoRoot "crates/opc-api/src/lib.rs"
$rustLibContent = Get-Content -Raw -Path $rustLibPath

$rustMounts = @{}
$nestMatches = [regex]::Matches($rustLibContent, '\.nest\(\s*"([^"]+)"\s*,\s*routes::([a-z0-9_]+)::([a-z0-9_]+)\(\)\s*\)')
foreach ($m in $nestMatches) {
    $prefix = $m.Groups[1].Value
    $key = "$($m.Groups[2].Value)::$($m.Groups[3].Value)"
    if (-not $rustMounts.ContainsKey($key)) {
        $rustMounts[$key] = New-Object System.Collections.Generic.List[string]
    }
    if (-not $rustMounts[$key].Contains($prefix)) {
        $rustMounts[$key].Add($prefix)
    }
}

$rustRoutes = New-Object System.Collections.Generic.HashSet[string]
$rustDirectMatches = [regex]::Matches($rustLibContent, '\.route\(\s*"([^"]+)"\s*,\s*(get|post|put|patch|delete)\(')
foreach ($m in $rustDirectMatches) {
    $path = Normalize-RoutePath $m.Groups[1].Value
    $method = $m.Groups[2].Value.ToUpperInvariant()
    [void]$rustRoutes.Add("$method $path")
}

$rustRouteFiles = Get-ChildItem -Path (Join-Path $repoRoot "crates/opc-api/src/routes") -Filter "*.rs"
foreach ($file in $rustRouteFiles) {
    if ($file.Name -eq "mod.rs") { continue }
    $modName = [System.IO.Path]::GetFileNameWithoutExtension($file.Name)
    $content = Get-Content -Raw -Path $file.FullName

    # Tach tung ham pub fn <fn_name>() -> Router<AppState>
    $fnMatches = [regex]::Matches($content, 'pub fn ([a-z0-9_]+)\(\)\s*->\s*Router<AppState>\s*\{([\s\S]*?)\n\}')
    foreach ($fm in $fnMatches) {
        $fnName = $fm.Groups[1].Value
        $fnBody = $fm.Groups[2].Value
        $key = "${modName}::${fnName}"
        $prefixes = if ($rustMounts.ContainsKey($key)) { $rustMounts[$key] } else { @("") }

        $routeCalls = [regex]::Matches($fnBody, '\.route\(\s*"([^"]+)"\s*,\s*([^()]+(?:\([^()]*\)[^()]*)*)\)')
        foreach ($rc in $routeCalls) {
            $sub = $rc.Groups[1].Value
            $handlerExpr = $rc.Groups[2].Value
            $methods = [regex]::Matches($handlerExpr, '\b(get|post|put|patch|delete)\s*\(') |
                ForEach-Object { $_.Groups[1].Value.ToUpperInvariant() } |
                Select-Object -Unique

            foreach ($prefix in $prefixes) {
                $fullPath = Join-MountAndSubpath -Prefix $prefix -Subpath $sub
                foreach ($method in $methods) {
                    [void]$rustRoutes.Add("$method $fullPath")
                }
            }
        }
    }
}

# ---- 3. Ghi file parity & bao cao diff -----------------------------------
$sortedNode = $nodeRoutes | Sort-Object
$sortedRust = $rustRoutes | Sort-Object

$nodeOutPath = Join-Path $parityDir "node_routes.txt"
$rustOutPath = Join-Path $parityDir "rust_routes.txt"
$diffOutPath = Join-Path $parityDir "route_diff.md"

$sortedNode | Set-Content -Path $nodeOutPath -Encoding UTF8
$sortedRust | Set-Content -Path $rustOutPath -Encoding UTF8

$onlyNode = $sortedNode | Where-Object { -not $rustRoutes.Contains($_) }
$onlyRust = $sortedRust | Where-Object { -not $nodeRoutes.Contains($_) }
$matched  = $sortedNode | Where-Object { $rustRoutes.Contains($_) }

$report = New-Object System.Collections.Generic.List[string]
$report.Add("# Route Parity Report (Node.js vs Rust)")
$report.Add("")
$report.Add("- Node routes: $($sortedNode.Count)")
$report.Add("- Rust routes: $($sortedRust.Count)")
$report.Add("- Matched: $($matched.Count)")
$report.Add("- Only in Node (backlog to port): $($onlyNode.Count)")
$report.Add("- Only in Rust: $($onlyRust.Count)")
$report.Add("")
$report.Add("## Only in Node (cần port hoặc xác nhận bỏ)")
$report.Add("")
if ($onlyNode.Count -eq 0) {
    $report.Add("_Không còn route nào thiếu ở Rust._")
} else {
    foreach ($r in $onlyNode) { $report.Add("- ``$r``") }
}
$report.Add("")
$report.Add("## Only in Rust")
$report.Add("")
if ($onlyRust.Count -eq 0) {
    $report.Add("_Không có._")
} else {
    foreach ($r in $onlyRust) { $report.Add("- ``$r``") }
}
$report.Add("")
$report.Add("## Matched")
$report.Add("")
foreach ($r in $matched) { $report.Add("- ``$r``") }

$report | Set-Content -Path $diffOutPath -Encoding UTF8

Write-Host "Route parity check complete:"
Write-Host "  Node: $($sortedNode.Count) | Rust: $($sortedRust.Count) | Matched: $($matched.Count) | Missing in Rust: $($onlyNode.Count)"

if ($Strict -and $onlyNode.Count -gt 0) {
    [Console]::Error.WriteLine("Strict mode failed: $($onlyNode.Count) Node routes missing in Rust.")
    exit 1
}
