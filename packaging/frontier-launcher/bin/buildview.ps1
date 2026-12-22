# The shader-build view, drawn inside the launcher's own window (no window of its own; dot-sourced by
# launcher.ps1): one picture fills the view and the player moves between them (arrows, Left/Right, a click;
# on its own every 8 s; up to 50, shuffled, only those that fill the view). Along the bottom, the build's
# progress, read from the file launch.ps1 and velo write
# (VELO_PRECOMPILE_PROGRESS: what, done, total, rate, seconds left, ended; "check" while velo looks, "game"
# when the game starts). The pictures, in order: the launcher cover (bin\wizard\cover-cta.png if the
# player put one there, else an original drawn here), a title cover (bin\wizard\cover-title.jpg, else
# a titled card), one
# picture from each folder of bin\wizard\wallpapers (the cut nearest the view's shape),
# then the player's F11 screenshots. None of the game's art is shipped: only what the player put there.
# The same folder, and the F11 screenshots, skin the setup pages (New-WizardBackdrop).

if (-not $Theme) {
    $Theme = @{ Back = [System.Drawing.Color]::FromArgb(16, 10, 24); Panel = [System.Drawing.Color]::FromArgb(27, 16, 38); Field = [System.Drawing.Color]::FromArgb(40, 25, 55)
        Border = [System.Drawing.Color]::FromArgb(88, 56, 110); Text = [System.Drawing.Color]::FromArgb(250, 240, 248); Muted = [System.Drawing.Color]::FromArgb(196, 170, 206)
        Heading = [System.Drawing.Color]::FromArgb(255, 150, 92); Accent = [System.Drawing.Color]::FromArgb(255, 46, 140) }
}
$wallpapersDir = Join-Path $PSScriptRoot 'wizard\wallpapers'

# $Pixels: the size in pixels (drawing into a bitmap, whatever the screen's scaling), else points.
function New-BuildFont([float]$size, [System.Drawing.FontStyle]$style = 'Regular', [switch]$Pixels) {
    $unit = if ($Pixels) { [System.Drawing.GraphicsUnit]::Pixel } else { [System.Drawing.GraphicsUnit]::Point }
    foreach ($name in 'Bahnschrift SemiBold Condensed', 'Bahnschrift SemiBold', 'Bahnschrift') {
        $f = New-Object System.Drawing.Font($name, $size, $style, $unit)
        if ($f.Name -eq $name) { return $f }
        $f.Dispose()
    }
    New-Object System.Drawing.Font('Segoe UI Semibold', $size, $style, $unit)
}

# The original launcher cover, in the launcher colours (the launcher header's
# sunset): a night sky to neon pink to orange, a striped sun on the horizon, a road to it, and the title.
function New-CtaCover([int]$w, [int]$h) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'; $g.TextRenderingHint = 'AntiAliasGridFit'
    $sky = New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle(0, 0, $w, $h)), [System.Drawing.Color]::Black, [System.Drawing.Color]::Black, 90.0)
    $blend = New-Object System.Drawing.Drawing2D.ColorBlend(4)
    $blend.Colors = @([System.Drawing.Color]::FromArgb(14, 8, 30), [System.Drawing.Color]::FromArgb(58, 18, 74), [System.Drawing.Color]::FromArgb(196, 30, 118), [System.Drawing.Color]::FromArgb(255, 128, 64))
    $blend.Positions = @(0.0, 0.35, 0.62, 1.0)
    $sky.InterpolationColors = $blend
    $g.FillRectangle($sky, 0, 0, $w, $h)
    # A few stars in the dark top.
    $rnd = New-Object System.Random(7)
    $star = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(170, 255, 240, 250))
    for ($i = 0; $i -lt 40; $i++) { $s = 1 + $rnd.Next(2); $g.FillEllipse($star, $rnd.Next($w), $rnd.Next([int]($h * 0.35)), $s, $s) }
    # The sun, cut by bands that widen toward the horizon.
    $horizon = [int]($h * 0.66)
    $r = [int]($w * 0.30)
    $cx = [int]($w / 2); $cy = $horizon - [int]($r * 0.35)
    $sunRect = New-Object System.Drawing.Rectangle(($cx - $r), ($cy - $r), (2 * $r), (2 * $r))
    $sun = New-Object System.Drawing.Drawing2D.LinearGradientBrush($sunRect, [System.Drawing.Color]::FromArgb(255, 236, 120), [System.Drawing.Color]::FromArgb(255, 70, 150), 90.0)
    $clip = New-Object System.Drawing.Region((New-Object System.Drawing.Rectangle(0, 0, $w, $horizon)))
    $band = 0
    for ($y = $cy; $y -lt $horizon; $y += 4 + $band) { $clip.Exclude((New-Object System.Drawing.Rectangle(0, $y, $w, (1 + [int]($band / 2))))); $band += 1 }
    $g.Clip = $clip
    $g.FillEllipse($sun, $sunRect)
    $g.ResetClip()
    # The ground: dark, with a road running to the sun and grid lines.
    $ground = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(22, 8, 34))
    $g.FillRectangle($ground, 0, $horizon, $w, $h - $horizon)
    $line = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(200, 255, 46, 140), 1.4)
    for ($i = -8; $i -le 8; $i++) { $g.DrawLine($line, $cx, $horizon, ($cx + $i * $w / 4), $h) }
    $yy = 2.0
    while ($horizon + $yy -lt $h) { $g.DrawLine($line, 0, [int]($horizon + $yy), $w, [int]($horizon + $yy)); $yy *= 1.45 }
    $road = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(36, 14, 46))
    $g.FillPolygon($road, @((New-Object System.Drawing.Point(($cx - 3), $horizon)), (New-Object System.Drawing.Point(($cx + 3), $horizon)), (New-Object System.Drawing.Point(($cx + [int]($w * 0.22)), $h)), (New-Object System.Drawing.Point(($cx - [int]($w * 0.22)), $h))))
    $dash = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 200, 120))
    $t = 0.06
    while ($t -lt 1.0) {
        $y0 = $horizon + ($h - $horizon) * $t; $y1 = $horizon + ($h - $horizon) * ($t + $t * 0.25)
        $g.FillRectangle($dash, [single]($cx - 1 - 3 * $t), [single]$y0, [single](2 + 6 * $t), [single]([Math]::Max(1, $y1 - $y0)))
        $t *= 1.6
    }
    # The title, stacked, with a soft glow.
    $title = New-BuildFont ([single]($w * 0.2)) 'Bold' -Pixels
    $fmt = New-Object System.Drawing.StringFormat; $fmt.Alignment = 'Center'
    $words = @('VELO', 'DUSK', 'RUNTIME')
    $ty = [int]($h * 0.07)
    foreach ($word in $words) {
        foreach ($o in 4, 2) {
            $glow = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(60, 255, 46, 140))
            $g.DrawString($word, $title, $glow, (New-Object System.Drawing.RectangleF((-$o), ($ty + $o), $w, $title.Height)), $fmt)
            $glow.Dispose()
        }
        $g.DrawString($word, $title, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF(0, $ty, $w, $title.Height)), $fmt)
        $ty += [int]($title.Height * 0.86)
    }
    $small = New-BuildFont ([single]($w * 0.06)) -Pixels
    $g.DrawString('XBOX SERIES · D3D12', $small, (New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(230, 255, 200, 150))), (New-Object System.Drawing.RectangleF(0, ($h - $small.Height * 1.8), $w, $small.Height)), $fmt)
    $g.Dispose()
    $bmp
}

# Optional user-supplied title cover in bin\wizard; else a neutral titled card.
function Get-TitleCover([int]$w, [int]$h) {
    foreach ($n in 'cover-title.jpg', 'cover-title.png', 'cover-title.jpeg', 'cover-title.webp') {
        $f = Join-Path $PSScriptRoot "wizard\$n"
        if (Test-Path -LiteralPath $f) { return $f }
    }
    New-TitleCard $w $h
}
function New-TitleCard([int]$w, [int]$h) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'; $g.TextRenderingHint = 'AntiAliasGridFit'
    $g.Clear($Theme.Field)
    $fmt = New-Object System.Drawing.StringFormat; $fmt.Alignment = 'Center'; $fmt.LineAlignment = 'Center'
    $big = New-BuildFont ([single]($w * 0.12)) -Pixels
    $g.DrawString("XBOX SERIES`nRUNTIME", $big, (New-Object System.Drawing.SolidBrush($Theme.Text)), (New-Object System.Drawing.RectangleF(0, 0, $w, ($h * 0.8))), $fmt)
    $note = New-Object System.Drawing.Font('Segoe UI', [single]([Math]::Max(10, $w * 0.04)), [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
    $g.DrawString("Your cover here:`nbin\wizard\cover-title.jpg", $note, (New-Object System.Drawing.SolidBrush($Theme.Muted)), (New-Object System.Drawing.RectangleF(0, ($h * 0.72), $w, ($h * 0.2))), $fmt)
    $g.Dispose()
    $bmp
}


# A picture from a file as a GDI+ bitmap. GDI+ reads no WebP: that goes through Windows' own decoder (WIC,
# by WPF), as a PNG in memory, then copied out so nothing stays tied to the stream.
function Import-Picture([string]$path) {
    if ([IO.Path]::GetExtension($path) -ne '.webp') { return [System.Drawing.Image]::FromFile($path) }
    Add-Type -AssemblyName PresentationCore, WindowsBase
    $dec = [System.Windows.Media.Imaging.BitmapDecoder]::Create((New-Object Uri($path)), [System.Windows.Media.Imaging.BitmapCreateOptions]::None, [System.Windows.Media.Imaging.BitmapCacheOption]::OnLoad)
    $enc = New-Object System.Windows.Media.Imaging.PngBitmapEncoder
    $enc.Frames.Add([System.Windows.Media.Imaging.BitmapFrame]::Create($dec.Frames[0]))
    $ms = New-Object IO.MemoryStream
    try {
        $enc.Save($ms); $ms.Position = 0
        $tmp = [System.Drawing.Image]::FromStream($ms)
        try { New-Object System.Drawing.Bitmap($tmp) } finally { $tmp.Dispose() }
    } finally { $ms.Dispose() }
}
$pictureKinds = '.jpg', '.jpeg', '.png', '.webp'
# An image's size from its header, without decoding it (remembered: the backdrop asks at every page).
$script:imageSizes = @{}
function Get-ImageSize([string]$path) {
    if ($script:imageSizes.ContainsKey($path)) { return $script:imageSizes[$path] }
    if ([IO.Path]::GetExtension($path) -eq '.webp') { $i = Import-Picture $path; $sz = $i.Size; $i.Dispose() } else {
        $fs = [IO.File]::OpenRead($path)
        try { $i = [System.Drawing.Image]::FromStream($fs, $false, $false); $sz = $i.Size; $i.Dispose() } finally { $fs.Dispose() }
    }
    $script:imageSizes[$path] = $sz
    $sz
}
# The picture in wallpaper folder $folder whose shape is nearest $aspect (width / height); $null if none.
function Get-Wallpaper([string]$folder, [double]$aspect, [int]$width = 1920) {
    $d = Join-Path $wallpapersDir $folder
    if (-not (Test-Path -LiteralPath $d)) { return $null }
    $best = $null; $bestScore = [double]::MaxValue
    # (Recursing: a folder of folders, Postcards, gives its best of all of them.)
    foreach ($f in @(Get-ChildItem -LiteralPath $d -File -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in $pictureKinds })) {
        try {
            $sz = Get-ImageSize $f.FullName
            $score = [Math]::Abs([Math]::Log(($sz.Width / [double]$sz.Height) / $aspect)) * 10 + [Math]::Abs([Math]::Log($sz.Width / [double]$width)) * 0.1
            if ($score -lt $bestScore) { $best = $f.FullName; $bestScore = $score }
        } catch { }
    }
    $best
}

# Whether a picture of $sz fills a view of $w x $h well: its shape within a fifth of the view's, and at
# least three quarters of its width (the covers and the portrait posters were too small or too tall).
function Test-PictureFits($sz, [int]$w, [int]$h) {
    $ratio = ($sz.Width / [double]$sz.Height) / ($w / [double]$h)
    $ratio -ge 0.8 -and $ratio -le 1.25 -and $sz.Width -ge $w * 0.75
}
# The slides for a view of $w x $h: @(file, caption) each, in a random order, at most 50: every picture of
# the player's artwork folders and F11 screenshots that fills the view (no covers: too small for it).
function Get-BuildSlides([int]$w, [int]$h) {
    $pool = [System.Collections.Generic.List[object]]::new()
    if (Test-Path -LiteralPath $wallpapersDir) {
        foreach ($f in @(Get-ChildItem -LiteralPath $wallpapersDir -File -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in $pictureKinds })) {
            try { if (Test-PictureFits (Get-ImageSize $f.FullName) $w $h) { $pool.Add(@($f.FullName, ($f.Directory.Name -replace '_', ' '))) } } catch { }
        }
    }
    $shots = Join-Path (Split-Path $PSScriptRoot) 'screenshots'
    if (Test-Path -LiteralPath $shots) {
        foreach ($f in @(Get-ChildItem -LiteralPath $shots -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in '.png', '.webp' })) {
            try { if (Test-PictureFits (Get-ImageSize $f.FullName) $w $h) { $pool.Add(@($f.FullName, "Your screenshot, $($f.LastWriteTime.ToString('d MMM yyyy HH:mm'))")) } } catch { }
        }
    }
    $slides = [System.Collections.Generic.List[object]]::new()
    # (Shuffled by position: piping the pairs through Get-Random unrolled them into loose strings.)
    if ($pool.Count) { foreach ($i in @(0..($pool.Count - 1) | Get-Random -Count ([Math]::Min(50, $pool.Count)))) { $slides.Add($pool[$i]) } }
    # Nothing that fits: our own picture, so the view still has one.
    if (-not $slides.Count) { $slides.Add(@((New-CtaCover 600 840), 'velo')) }
    , $slides
}

# The view's state (one view at a time).
$script:bv = @{}
# Loaded slides: index -> @(picture at the view's size at most, its blurred backdrop); the shown one and its
# neighbours kept.
function Get-BuildSlide([int]$i) {
    $bv = $script:bv
    if ($bv.Loaded.ContainsKey($i)) { return $bv.Loaded[$i] }
    $src = $bv.Slides[$i][0]
    $img = if ($src -is [string]) { try { Import-Picture $src } catch { New-TitleCard 600 840 } } else { $src }
    $fit = [Math]::Min(1.0, [Math]::Min($bv.W / [double]$img.Width, $bv.H / [double]$img.Height))
    $pic = $img
    if ($fit -lt 1.0) {
        $pic = New-Object System.Drawing.Bitmap([int]($img.Width * $fit), [int]($img.Height * $fit))
        $g = [System.Drawing.Graphics]::FromImage($pic); $g.InterpolationMode = 'HighQualityBicubic'; $g.DrawImage($img, 0, 0, $pic.Width, $pic.Height); $g.Dispose()
        if ($src -is [string]) { $img.Dispose() }
    }
    $tiny = New-Object System.Drawing.Bitmap(24, [Math]::Max(1, [int](24 * $pic.Height / $pic.Width)))
    $g = [System.Drawing.Graphics]::FromImage($tiny); $g.InterpolationMode = 'HighQualityBilinear'; $g.DrawImage($pic, 0, 0, $tiny.Width, $tiny.Height); $g.Dispose()
    $bv.Loaded[$i] = @($pic, $tiny)
    foreach ($k in @($bv.Loaded.Keys)) {
        $dist = [Math]::Min([Math]::Abs($k - $i), $bv.Slides.Count - [Math]::Abs($k - $i))
        if ($dist -gt 1 -and $bv.Slides[$k][0] -is [string]) { $bv.Loaded[$k][0].Dispose(); $bv.Loaded[$k][1].Dispose(); $bv.Loaded.Remove($k) }
    }
    $bv.Loaded[$i]
}
function Move-BuildSlide([int]$by) {
    $bv = $script:bv
    if ($bv.Slides.Count -lt 2) { return }
    $bv.At = ($bv.At + $by + $bv.Slides.Count) % $bv.Slides.Count
    $bv.Canvas.Invalidate()
}

# The view, filling $parent: reads $progressFile; $onGame runs once the game starts ("game"), $onFail with
# a reason if $isAlive (a scriptblock: is the start still running?) turns false before that.
function Show-BuildView($parent, [string]$progressFile, [scriptblock]$onGame, [scriptblock]$isAlive, [scriptblock]$onFail) {
    $w = [Math]::Max(640, $parent.ClientSize.Width); $h = [Math]::Max(360, $parent.ClientSize.Height)
    $canvas = New-Object System.Windows.Forms.Panel
    $canvas.Dock = 'Fill'
    $canvas.BackColor = [System.Drawing.Color]::Black
    $canvas.GetType().GetProperty('DoubleBuffered', [System.Reflection.BindingFlags]'Instance,NonPublic').SetValue($canvas, $true)
    $script:bv = @{
        Canvas = $canvas; W = $w; H = $h; At = 0; Fraction = 0.0; Status = 'Checking what needs building...'; Pct = ''
        Slides = (Get-BuildSlides $w $h); Loaded = @{}; File = $progressFile; OnGame = $onGame; IsAlive = $isAlive; OnFail = $onFail; Ended = $false
        FontTitle = (New-BuildFont ([single]($h * 0.036)) 'Regular' -Pixels)
        FontText = (New-Object System.Drawing.Font('Segoe UI', [single]([Math]::Max(11, $h * 0.022)), [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel))
        FontPct = (New-BuildFont ([single]($h * 0.04)) 'Regular' -Pixels)
        FontArrow = (New-BuildFont ([single]($h * 0.09)) 'Regular' -Pixels)
        Strip = [int]($h * 0.2); ArrowW = [int]($w * 0.07)
    }
    $canvas.Add_Paint({
        param($s, $e)
        $g = $e.Graphics
        $g.SmoothingMode = 'AntiAlias'; $g.TextRenderingHint = 'AntiAliasGridFit'; $g.InterpolationMode = 'HighQualityBicubic'
        $cw = $s.ClientSize.Width; $ch = $s.ClientSize.Height
        $img, $bd = Get-BuildSlide $script:bv.At
        # The backdrop fills the canvas (cropped to it), darkened; the picture over it whole, as large as fits.
        $scale = [Math]::Max($cw / $bd.Width, $ch / $bd.Height)
        $bw = $bd.Width * $scale; $bh = $bd.Height * $scale
        $g.DrawImage($bd, [single](($cw - $bw) / 2), [single](($ch - $bh) / 2), [single]$bw, [single]$bh)
        $dark = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(140, 10, 6, 16)); $g.FillRectangle($dark, 0, 0, $cw, $ch); $dark.Dispose()
        $fit = [Math]::Min($cw / $img.Width, $ch / $img.Height)
        $iw = $img.Width * $fit; $ih = $img.Height * $fit
        $g.DrawImage($img, [single](($cw - $iw) / 2), [single](($ch - $ih) / 2), [single]$iw, [single]$ih)
        # The arrows (only with more than one slide).
        if ($script:bv.Slides.Count -gt 1) {
            $ab = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(70, 0, 0, 0))
            $g.FillRectangle($ab, 0, 0, $script:bv.ArrowW, $ch - $script:bv.Strip); $g.FillRectangle($ab, $cw - $script:bv.ArrowW, 0, $script:bv.ArrowW, $ch - $script:bv.Strip); $ab.Dispose()
            $fmt = New-Object System.Drawing.StringFormat; $fmt.Alignment = 'Center'; $fmt.LineAlignment = 'Center'
            $g.DrawString('<', $script:bv.FontArrow, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF(0, 0, $script:bv.ArrowW, ($ch - $script:bv.Strip))), $fmt)
            $g.DrawString('>', $script:bv.FontArrow, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF(($cw - $script:bv.ArrowW), 0, $script:bv.ArrowW, ($ch - $script:bv.Strip))), $fmt)
        }
        # The strip: a dark band with the slide count, the title, the bar and the count.
        $band = New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle(0, ($ch - $script:bv.Strip - 40), $cw, ($script:bv.Strip + 40))), [System.Drawing.Color]::FromArgb(0, 10, 6, 16), [System.Drawing.Color]::FromArgb(235, 10, 6, 16), 90.0)
        $g.FillRectangle($band, 0, $ch - $script:bv.Strip - 40, $cw, $script:bv.Strip + 40); $band.Dispose()
        $m = [int]($cw * 0.04)
        $y = $ch - $script:bv.Strip + [int]($script:bv.Strip * 0.08)
        $g.DrawString('Building the game''s shaders', $script:bv.FontTitle, [System.Drawing.Brushes]::White, $m, $y)
        $right = New-Object System.Drawing.StringFormat; $right.Alignment = 'Far'
        # (no name or description of the picture: only where it is in the round)
        $cap = "$($script:bv.At + 1) / $($script:bv.Slides.Count)"
        $mb = New-Object System.Drawing.SolidBrush($Theme.Muted)
        $g.DrawString($cap, $script:bv.FontText, $mb, (New-Object System.Drawing.RectangleF(0, ($y + 6), ($cw - $m), $script:bv.FontText.Height * 1.4)), $right)
        $by = $y + [int]($script:bv.FontTitle.Height * 1.25)
        $bhgt = [Math]::Max(8, [int]($script:bv.Strip * 0.09))
        $track = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(150, 40, 25, 55)); $g.FillRectangle($track, $m, $by, $cw - 2 * $m, $bhgt); $track.Dispose()
        $fw = [int](($cw - 2 * $m) * [Math]::Min(1.0, $script:bv.Fraction))
        if ($fw -gt 0) {
            $r = New-Object System.Drawing.Rectangle($m, $by, $fw, $bhgt)
            $fb = New-Object System.Drawing.Drawing2D.LinearGradientBrush($r, [System.Drawing.Color]::FromArgb(255, 46, 140), [System.Drawing.Color]::FromArgb(255, 128, 64), 0.0)
            $g.FillRectangle($fb, $r); $fb.Dispose()
        }
        $ty = $by + $bhgt + [int]($script:bv.Strip * 0.07)
        $g.DrawString($script:bv.Status, $script:bv.FontText, $mb, $m, $ty)
        $hb = New-Object System.Drawing.SolidBrush($Theme.Heading)
        $g.DrawString($script:bv.Pct, $script:bv.FontPct, $hb, (New-Object System.Drawing.RectangleF(0, ($ty - 4), ($cw - $m), $script:bv.FontPct.Height * 1.3)), $right)
        $hb.Dispose(); $mb.Dispose()
    })
    
    $canvas.Add_MouseClick({
        param($s, $e)
        if ($e.Y -gt $s.ClientSize.Height - $script:bv.Strip) { return }
        if ($e.X -lt $s.ClientSize.Width / 2) { Move-BuildSlide -1 } else { Move-BuildSlide 1 }
        $script:bv.Rotate.Stop(); $script:bv.Rotate.Start()
    })
    $rotate = New-Object System.Windows.Forms.Timer
    $rotate.Interval = 8000
    $rotate.Add_Tick({ Move-BuildSlide 1 })
    $script:bv.Rotate = $rotate
    $poll = New-Object System.Windows.Forms.Timer
    $poll.Interval = 250
    $poll.Add_Tick({ Update-BuildView })
    $script:bv.Poll = $poll
    $parent.Controls.Add($canvas)
    $canvas.BringToFront()
    $canvas.Focus() | Out-Null
    $rotate.Start(); $poll.Start()
}
# Left / Right from the form's key handler while the view shows.
function Send-BuildKey($key) {
    if (-not $script:bv.Canvas) { return $false }
    if ($key -eq 'Left') { Move-BuildSlide -1 } elseif ($key -eq 'Right') { Move-BuildSlide 1 } else { return $false }
    $script:bv.Rotate.Stop(); $script:bv.Rotate.Start()
    $true
}
function Update-BuildView {
    $bv = $script:bv
    if ($bv.Ended) { return }
    try {
        if (Test-Path -LiteralPath $bv.File) {
            $f = (Get-Content -LiteralPath $bv.File -Raw -ErrorAction Stop) -split "`t"
            $what = $f[0].Trim()
            if ($what -eq 'game') {
                $bv.Ended = $true; $bv.Poll.Stop()
                $bv.Fraction = 1.0; $bv.Pct = '100%'; $bv.Status = 'Starting the game...'; $bv.Canvas.Invalidate()
                & $bv.OnGame
                return
            }
            if ($what -eq 'check') { $bv.Status = 'Checking what needs building...' }
            elseif ($f.Count -ge 5 -and [double]$f[2] -gt 0) {
                $n = [double]$f[1]; $total = [double]$f[2]; $left = [int]$f[4]
                $bv.Fraction = $n / $total
                $bv.Status = '{0:N0} of {1:N0} {2}   |   {3}/s   |   {4}:{5:00} left' -f $n, $total, $what, $f[3], [int][Math]::Floor($left / 60), ($left % 60)
                $bv.Pct = '{0:0}%' -f (100 * $bv.Fraction)
            }
            $bv.Canvas.Invalidate()
        }
    } catch { }
    if ($bv.IsAlive -and -not (& $bv.IsAlive)) {
        $bv.Ended = $true; $bv.Poll.Stop()
        & $bv.OnFail
    }
}
# The view taken away (the start failed): the launcher shows again.
function Close-BuildView {
    $bv = $script:bv
    if (-not $bv.Canvas) { return }
    $bv.Poll.Stop(); $bv.Rotate.Stop()
    $bv.Canvas.Parent.Controls.Remove($bv.Canvas)
    $bv.Canvas.Dispose()
    foreach ($k in @($bv.Loaded.Keys)) { if ($bv.Slides[$k][0] -is [string]) { $bv.Loaded[$k][0].Dispose() } }
    $script:bv = @{}
}

# ---- The setup pages' backdrop: a random one of the player's artwork (bin\wizard\wallpapers), cropped to
# the page, darkened so the text stays readable, darker still on the left where the questions are. A new
# pick at each page; $null without the folder (the page keeps its plain colour).
$script:wallFolders = $null
$script:wallLast = ''
$script:wallPath = $null
function New-WizardBackdrop([int]$w, [int]$h, [switch]$Again) {
    if ($w -lt 50 -or $h -lt 50) { return $null }
    # -Again: the same picture at a new size (after a resize).
    if ($Again -and $script:wallPath) { $path = $script:wallPath } else {
    # The sets: each folder that holds pictures (a postcard each, not Postcards as one), with the cut nearest
    # the page's shape. Only those whose cut is within a fifth of the page's shape and at least three
    # quarters of its width: the map and cover posters are portrait only, and a tall picture cropped to a
    # wide page showed a thin slice of it (10 Dec).
    if ($null -eq $script:wallFolders) {
        $script:wallFolders = @(if (Test-Path -LiteralPath $wallpapersDir) {
            Get-ChildItem -LiteralPath $wallpapersDir -Directory -Recurse | Where-Object { @(Get-ChildItem -LiteralPath $_.FullName -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in $pictureKinds }).Count } |
                ForEach-Object { $_.FullName.Substring($wallpapersDir.Length).TrimStart('\') }
        })
    }
    $aspect = $w / [double]$h
    $fits = @($script:wallFolders | Where-Object {
        $p = Get-Wallpaper $_ $aspect $w
        if (-not $p) { return $false }
        $sz = Get-ImageSize $p
        $ratio = ($sz.Width / [double]$sz.Height) / $aspect
        $ratio -ge 0.8 -and $ratio -le 1.25 -and $sz.Width -ge $w * 0.75
    })
    # And the player's F11 screenshots that fill the page (each one a set of its own): with no artwork pack,
    # they alone skin the pages.
    $shotsDir = Join-Path (Split-Path $PSScriptRoot) 'screenshots'
    if (Test-Path -LiteralPath $shotsDir) {
        $fits += @(Get-ChildItem -LiteralPath $shotsDir -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in $pictureKinds } |
            Sort-Object LastWriteTime -Descending | Select-Object -First 50 | Where-Object {
                try { $sz = Get-ImageSize $_.FullName; $r = ($sz.Width / [double]$sz.Height) / $aspect; $r -ge 0.8 -and $r -le 1.25 -and $sz.Width -ge $w * 0.75 } catch { $false }
            } | ForEach-Object { '>' + $_.FullName })
    }
    if (-not $fits.Count) { return $null }
    # Not the same set twice in a row.
    $pool = @($fits | Where-Object { $_ -ne $script:wallLast })
    if (-not $pool.Count) { $pool = $fits }
    $folder = $pool[(Get-Random -Maximum $pool.Count)]
    $script:wallLast = $folder
    # ('>' and a path: a screenshot, used whole.)
    $path = if ($folder.StartsWith('>')) { $folder.Substring(1) } else { Get-Wallpaper $folder ($w / [double]$h) $w }
    }
    if (-not $path) { return $null }
    $script:wallPath = $path
    try { $img = Import-Picture $path } catch { return $null }
    try {
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.InterpolationMode = 'HighQualityBicubic'
        $scale = [Math]::Max($w / [double]$img.Width, $h / [double]$img.Height)
        $iw = $img.Width * $scale; $ih = $img.Height * $scale
        $g.DrawImage($img, [single](($w - $iw) / 2), [single](($h - $ih) / 3), [single]$iw, [single]$ih)
        $shade = New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle(0, 0, $w, $h)), [System.Drawing.Color]::FromArgb(236, 16, 10, 24), [System.Drawing.Color]::FromArgb(176, 16, 10, 24), 0.0)
        $g.FillRectangle($shade, 0, 0, $w, $h); $shade.Dispose()
        $g.Dispose()
        $bmp
    } finally { $img.Dispose() }
}
