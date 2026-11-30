param([string]$OutputPath = "$PSScriptRoot/../../apps/ios/TactInputApp/Assets.xcassets/AppIcon.appiconset/AppIcon.png")
Add-Type -AssemblyName System.Drawing
$bitmap = [Drawing.Bitmap]::new(1024,1024,[Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [Drawing.Graphics]::FromImage($bitmap)
$g.SmoothingMode = [Drawing.Drawing2D.SmoothingMode]::AntiAlias
$background = [Drawing.Drawing2D.LinearGradientBrush]::new([Drawing.Point]::new(0,0),[Drawing.Point]::new(1024,1024),[Drawing.Color]::FromArgb(21,37,77),[Drawing.Color]::FromArgb(36,98,168))
$g.FillRectangle($background,0,0,1024,1024)
function FillRounded($x,$y,$w,$h,$r,$color) {
 $path=[Drawing.Drawing2D.GraphicsPath]::new(); $d=2*$r
 $path.AddArc($x,$y,$d,$d,180,90); $path.AddArc($x+$w-$d,$y,$d,$d,270,90)
 $path.AddArc($x+$w-$d,$y+$h-$d,$d,$d,0,90); $path.AddArc($x,$y+$h-$d,$d,$d,90,90); $path.CloseFigure()
 $brush=[Drawing.SolidBrush]::new($color); $g.FillPath($brush,$path); $brush.Dispose(); $path.Dispose()
}
# Three tactile keys above a single centered stem form a clear T monogram.
foreach($x in @(188,412,636)) { FillRounded $x 230 200 200 42 ([Drawing.Color]::FromArgb(242,248,255)) }
FillRounded 412 454 200 200 42 ([Drawing.Color]::FromArgb(115,226,228))
FillRounded 300 700 424 84 36 ([Drawing.Color]::FromArgb(242,248,255))
$bitmap.Save([IO.Path]::GetFullPath($OutputPath),[Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $background.Dispose(); $bitmap.Dispose()
