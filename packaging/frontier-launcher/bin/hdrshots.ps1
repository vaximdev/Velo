# HDR screenshots for the launcher's HDR calibration (velo-gpu hdrshot.rs): F11 in play saves the scene before
# the tone mapping as <install>\hdrcalibration\hdr-<unix seconds>.lhdr; here they are listed and tone mapped
# again with the calibration's settings, live, as the game's tone mapping (shaders\replace\
# 7c649c422f6208e4.pixel.hdr.hlsl, native RenoDRT after RenoDX) would. The preview is an SDR view of the
# HDR picture: each channel's PQ level over the peak's, so the peak shows as white and the paper white as a
# light grey; on the HDR monitor in play the same settings look as they do in the game.

if (-not ('VeloHdrShot' -as [type])) {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.IO;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public class VeloHdrShot
{
    public int Width;
    public int Height;
    public float GameNits;
    public float PeakNits;
    public float[] Ungraded;
    public float[] Graded;

    static float Half(ushort h)
    {
        int e = (h >> 10) & 0x1f;
        int m = h & 0x3ff;
        float v;
        if (e == 0) v = m / 1024f / 16384f;
        else if (e == 31) v = 65504f;
        else v = (float)((1.0 + m / 1024.0) * Math.Pow(2, e - 15));
        return (h & 0x8000) != 0 ? -v : v;
    }

    public static VeloHdrShot Load(string path)
    {
        byte[] b = File.ReadAllBytes(path);
        if (b.Length < 24 || b[0] != (byte)'L' || b[1] != (byte)'H' || b[2] != (byte)'D' || b[3] != (byte)'R') return null;
        VeloHdrShot s = new VeloHdrShot();
        s.Width = BitConverter.ToInt32(b, 8);
        s.Height = BitConverter.ToInt32(b, 12);
        s.GameNits = BitConverter.ToSingle(b, 16);
        s.PeakNits = BitConverter.ToSingle(b, 20);
        int n = s.Width * s.Height * 3;
        if (s.Width <= 0 || s.Height <= 0 || b.Length < 24 + n * 4) return null;
        s.Ungraded = new float[n];
        s.Graded = new float[n];
        for (int i = 0; i < n; i++)
        {
            s.Ungraded[i] = Half(BitConverter.ToUInt16(b, 24 + i * 2));
            s.Graded[i] = Half(BitConverter.ToUInt16(b, 24 + n * 2 + i * 2));
        }
        return s;
    }

    // The shader's settings (RenoDXConfig): tone mapper 0 the game's curve, 1 RenoDRT, 2 ACES, 3 DICE, 4 Reinhard.
    public int ToneMapper = 1;
    public float Peak = 1000f, Game = 203f, Exposure = 1f, Highlights = 1f, Shadows = 1f, Contrast = 1f,
        Saturation = 1f, HighlightSaturation = 1f, Blowout = 0f, Flare = 0f, HueCorrection = 0.5f, GradeStrength = 1f;

    static float Luma(float r, float g, float b) { return 0.272228718f * r + 0.674081683f * g + 0.0536895208f * b; }
    static float Sat(float v) { return v < 0 ? 0 : (v > 1 ? 1 : v); }
    static float Clean(float v) { return float.IsNaN(v) ? 0f : Math.Max(0f, Math.Min(v, 65504f)); }
    static float Smooth(float a, float b, float x) { float t = Sat((x - a) / (b - a)); return t * t * (3 - 2 * t); }

    static void Saturate(float[] c, float y, float sat)
    {
        float eff = sat;
        if (sat > 1f)
        {
            float mn = Math.Min(c[0], Math.Min(c[1], c[2]));
            eff = (y > mn + 1e-6f) ? Math.Min(sat, y / (y - mn)) : sat;
        }
        else eff = Math.Max(sat, 0f);
        for (int i = 0; i < 3; i++) c[i] = Math.Max(y + (c[i] - y) * eff, 0f);
    }

    void Grade(float[] c, float peak)
    {
        for (int i = 0; i < 3; i++) c[i] = Clean(c[i]) * Math.Max(Exposure, 0f);
        float y = Luma(c[0], c[1], c[2]);
        if (y > 1e-6f)
        {
            float yn = y;
            if (Math.Abs(Contrast - 1f) > 0.001f) yn = (float)Math.Pow(Math.Max(yn / 0.18f, 1e-6f), Math.Max(Contrast, 0.05f)) * 0.18f;
            if (Math.Abs(Highlights - 1f) > 0.001f && yn > 0.18f) yn = (float)Math.Pow(yn / 0.18f, Math.Max(Highlights, 0.05f)) * 0.18f;
            if (Math.Abs(Shadows - 1f) > 0.001f && yn < 0.18f)
            {
                float s = Sat(yn / 0.18f);
                float e = (float)Math.Pow(2, 1f - Math.Max(0f, Math.Min(Shadows, 2f)));
                yn = (float)Math.Pow(s, e) * 0.18f;
            }
            if (Flare > 0.001f) { float k = Flare * 0.005f; yn = yn * (yn / (yn + k)); }
            for (int i = 0; i < 3; i++) c[i] *= yn / y;
        }
        float y2 = Luma(c[0], c[1], c[2]);
        if (Math.Abs(Saturation - 1f) > 0.001f) Saturate(c, y2, Saturation);
        if (Math.Abs(HighlightSaturation - 1f) > 0.001f && y2 > 0.18f)
        {
            float hw = Smooth(0.18f, Math.Max(peak, 1f), y2);
            Saturate(c, y2, 1f + (HighlightSaturation - 1f) * hw);
        }
        for (int i = 0; i < 3; i++) c[i] = Clean(c[i]);
    }

    static float Rational(float x, float sh, float peak, float wc)
    {
        if (x <= sh) return x;
        float d = Math.Max(peak - sh, 1e-4f);
        float u = (x - sh) / d;
        float w = Math.Max((wc - sh) / d, 1.5f);
        float y = (u * (1f + u / (w * w))) / (1f + u);
        return sh + d * Math.Min(y, 1f);
    }

    float Curve(float x, float peak)
    {
        x = Math.Max(x, 0f);
        switch (ToneMapper)
        {
            case 2:
                if (x <= 0.18f) return 0.18f * (float)Math.Pow(x / 0.18f, 1.10);
                return Rational(0.18f + (x - 0.18f) * 1.10f, peak * 0.45f, peak, Math.Max(12f, peak * 3f));
            case 3:
                {
                    float start = peak * 0.5f;
                    if (x <= start) return x;
                    float d = Math.Max(peak - start, 1e-4f);
                    return start + d * (1f - (float)Math.Exp(-(x - start) / d));
                }
            case 4:
                return Rational(x, Math.Min(peak * 0.35f, 1f), peak, Math.Max(10f, peak * 2.5f));
            default:
                return Rational(x, peak * 0.65f, peak, Math.Max(10f, peak * 2.5f));
        }
    }

    void Map(float[] c, float peak)
    {
        float y = Math.Max(Luma(c[0], c[1], c[2]), 0f);
        float ytm = Curve(y, peak);
        float[] bl = new float[3];
        float[] bc = new float[3];
        for (int i = 0; i < 3; i++) { bl[i] = y > 1e-6f ? c[i] * (ytm / y) : 0f; bc[i] = Math.Max(0f, Math.Min(Curve(c[i], peak), peak)); }
        float ml = Math.Max(bl[0], Math.Max(bl[1], bl[2]));
        if (ml > peak && ml > ytm + 1e-6f)
        {
            float t = Sat((peak - ytm) / (ml - ytm));
            for (int i = 0; i < 3; i++) bl[i] = ytm + (bl[i] - ytm) * t;
        }
        float h = Sat(HueCorrection);
        for (int i = 0; i < 3; i++) c[i] = bc[i] + (Math.Max(0f, Math.Min(bl[i], peak)) - bc[i]) * h;
        if (Blowout > 0.001f && ytm > 0.18f)
        {
            float yr = Math.Max(Luma(c[0], c[1], c[2]), 0f);
            float t = Sat((yr - 0.18f) / Math.Max(peak - 0.18f, 0.1f));
            float k = Sat(Blowout * t * t);
            for (int i = 0; i < 3; i++) c[i] += (yr - c[i]) * k;
        }
        for (int i = 0; i < 3; i++) c[i] = Math.Max(0f, Math.Min(c[i], peak));
    }

    static double Pq(double nits)
    {
        double n = Math.Max(nits, 0) / 10000.0;
        double p = Math.Pow(n, 0.1593017578125);
        return Math.Pow((0.8359375 + 18.8515625 * p) / (1 + 18.6875 * p), 78.84375);
    }

    // The picture with these settings, `width` wide, in HDR: Rec.709 linear, 1.0 = 80 nits (scRGB), written as
    // `LSRG`, width, height (u32), then RGB f32 a pixel, for velo.exe hdr-view to show on an HDR screen.
    public void WriteScRgb(int width, string path)
    {
        width = Math.Max(16, Math.Min(width, Width));
        int height = Math.Max(1, Height * width / Width);
        float peakN = Math.Max(Peak, 100f);
        float game = Math.Max(50f, Math.Min(Game, peakN));
        float ratio = Math.Max(peakN / game, 1f);
        byte[] buf = new byte[12 + width * height * 12];
        buf[0] = (byte)'L'; buf[1] = (byte)'S'; buf[2] = (byte)'R'; buf[3] = (byte)'G';
        Buffer.BlockCopy(BitConverter.GetBytes((uint)width), 0, buf, 4, 4);
        Buffer.BlockCopy(BitConverter.GetBytes((uint)height), 0, buf, 8, 4);
        float[] c = new float[3];
        float[] o = new float[3];
        int p = 12;
        for (int y = 0; y < height; y++)
        {
            int sy = Math.Min(Height - 1, y * Height / height);
            for (int x = 0; x < width; x++)
            {
                int sx = Math.Min(Width - 1, x * Width / width);
                int at = (sy * Width + sx) * 3;
                float g = Sat(GradeStrength);
                for (int i = 0; i < 3; i++)
                {
                    float u = Clean(Ungraded[at + i]);
                    float gr = Clean(Graded[at + i]);
                    c[i] = ToneMapper == 0 ? gr : u + (gr - u) * g;
                }
                Grade(c, ratio);
                if (ToneMapper == 0)
                {
                    if (Blowout > 0.001f)
                    {
                        float yv = Math.Max(Luma(c[0], c[1], c[2]), 0f);
                        float tv = Sat((yv - 0.18f) / Math.Max(ratio - 0.18f, 0.1f));
                        float k = Sat(Blowout * tv * tv);
                        for (int i = 0; i < 3; i++) c[i] += (yv - c[i]) * k;
                    }
                    for (int i = 0; i < 3; i++) c[i] = Math.Max(0f, Math.Min(c[i], ratio));
                }
                else Map(c, ratio);
                float scale = game / 80f;
                o[0] = Math.Max(0f, (1.70505f * c[0] - 0.62179f * c[1] - 0.08326f * c[2]) * scale);
                o[1] = Math.Max(0f, (-0.13026f * c[0] + 1.1408f * c[1] - 0.01055f * c[2]) * scale);
                o[2] = Math.Max(0f, (-0.024f * c[0] - 0.12897f * c[1] + 1.15297f * c[2]) * scale);
                Buffer.BlockCopy(o, 0, buf, p, 12);
                p += 12;
            }
        }
        string tmp = path + ".part";
        System.IO.File.WriteAllBytes(tmp, buf);
        if (System.IO.File.Exists(path)) System.IO.File.Delete(path);
        System.IO.File.Move(tmp, path);
    }

    // The picture with these settings, `width` wide (an SDR view: each channel's PQ level over the peak's).
    public Bitmap Render(int width)
    {
        width = Math.Max(16, Math.Min(width, Width));
        int height = Math.Max(1, Height * width / Width);
        float peakN = Math.Max(Peak, 100f);
        float game = Math.Max(50f, Math.Min(Game, peakN));
        float ratio = Math.Max(peakN / game, 1f);
        double top = Pq(peakN);
        Bitmap bmp = new Bitmap(width, height, PixelFormat.Format24bppRgb);
        BitmapData data = bmp.LockBits(new Rectangle(0, 0, width, height), ImageLockMode.WriteOnly, PixelFormat.Format24bppRgb);
        byte[] row = new byte[data.Stride];
        float[] c = new float[3];
        for (int y = 0; y < height; y++)
        {
            int sy = Math.Min(Height - 1, y * Height / height);
            for (int x = 0; x < width; x++)
            {
                int sx = Math.Min(Width - 1, x * Width / width);
                int at = (sy * Width + sx) * 3;
                float g = Sat(GradeStrength);
                for (int i = 0; i < 3; i++)
                {
                    float u = Clean(Ungraded[at + i]);
                    float gr = Clean(Graded[at + i]);
                    c[i] = ToneMapper == 0 ? gr : u + (gr - u) * g;
                }
                Grade(c, ratio);
                if (ToneMapper == 0)
                {
                    if (Blowout > 0.001f)
                    {
                        float yv = Math.Max(Luma(c[0], c[1], c[2]), 0f);
                        float tv = Sat((yv - 0.18f) / Math.Max(ratio - 0.18f, 0.1f));
                        float k = Sat(Blowout * tv * tv);
                        for (int i = 0; i < 3; i++) c[i] += (yv - c[i]) * k;
                    }
                    for (int i = 0; i < 3; i++) c[i] = Math.Max(0f, Math.Min(c[i], ratio));
                }
                else Map(c, ratio);
                // AP1 (nits) to Rec.709, then the SDR view.
                float r = (1.70505f * c[0] - 0.62179f * c[1] - 0.08326f * c[2]) * game;
                float gg = (-0.13026f * c[0] + 1.1408f * c[1] - 0.01055f * c[2]) * game;
                float b = (-0.024f * c[0] - 0.12897f * c[1] + 1.15297f * c[2]) * game;
                row[x * 3 + 2] = (byte)(255 * Math.Min(1.0, Pq(r) / top) + 0.5);
                row[x * 3 + 1] = (byte)(255 * Math.Min(1.0, Pq(gg) / top) + 0.5);
                row[x * 3 + 0] = (byte)(255 * Math.Min(1.0, Pq(b) / top) + 0.5);
            }
            Marshal.Copy(row, 0, new IntPtr(data.Scan0.ToInt64() + (long)y * data.Stride), row.Length);
        }
        bmp.UnlockBits(data);
        return bmp;
    }
}
'@
}

# The HDR screenshots in <root>\hdrcalibration, newest first.
function Get-HdrShots([string]$root) {
    if (-not $root) { $root = Split-Path -Parent $PSScriptRoot }
    $dir = Join-Path $root 'hdrcalibration'
    if (-not (Test-Path -LiteralPath $dir)) { return @() }
    @(Get-ChildItem -LiteralPath $dir -Filter '*.lhdr' -File | Sort-Object LastWriteTimeUtc -Descending)
}

function Get-HdrShotSignature($Shots) {
    $parts = [System.Collections.Generic.List[string]]::new()
    foreach ($s in @($Shots)) {
        if (-not $s) { continue }
        $ticks = if ($s.PSObject.Properties['LastWriteTimeUtc']) { $s.LastWriteTimeUtc.Ticks } else { 0 }
        $len = if ($s.PSObject.Properties['Length']) { $s.Length } else { 0 }
        $parts.Add("$($s.FullName)|$ticks|$len")
    }
    return ($parts -join "`n")
}

function Test-HdrShotListChanged($Previous, $Current) {
    return (Get-HdrShotSignature $Previous) -cne (Get-HdrShotSignature $Current)
}

# When the calibration last showed the screenshots (hdrcalibration\seen.txt): the Play screen offers the newer ones.
function Get-HdrShotsSeen {
    $f = Join-Path (Join-Path $Root 'hdrcalibration') 'seen.txt'
    $t = [datetime]::MinValue
    if (Test-Path -LiteralPath $f) { try { $t = [datetime]::FromBinary([long]((Get-Content -LiteralPath $f -Raw).Trim())) } catch { } }
    $t
}
function Set-HdrShotsSeen {
    $dir = Join-Path $Root 'hdrcalibration'
    if (-not (Test-Path -LiteralPath $dir)) { return }
    try { Set-Content -LiteralPath (Join-Path $dir 'seen.txt') -Value ([datetime]::Now.ToBinary()) -Encoding ascii } catch { }
}
