function Resolve-Symlinks {
    [CmdletBinding()]
    [OutputType([string])]
    param(
        [Parameter(Position = 0, Mandatory, ValueFromPipeline, ValueFromPipelineByPropertyName)]
        [string] $Path
    )

    [string] $separator = '/'
    [string[]] $parts = $Path.Split($separator)

    [string] $realPath = ''
    foreach ($part in $parts) {
        if ($realPath -and !$realPath.EndsWith($separator)) {
            $realPath += $separator
        }
        $realPath += $part
        $item = Get-Item -Force $realPath
        if ($item.Target) {
            $target = @($item.Target)[0]
            if ($target) {
                $realPath = $target.Replace('\', '/')
            }
        }
    }
    $realPath
}

$path=Resolve-Symlinks -Path $args[0]
Write-Host $path