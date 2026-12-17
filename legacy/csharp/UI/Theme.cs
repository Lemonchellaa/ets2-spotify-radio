using System.Drawing.Drawing2D;
using System.Drawing.Text;

namespace Ets2SpotifyRadio.UI;

internal static class Theme
{
    public static readonly Color Bg = Color.FromArgb(18, 18, 18);
    public static readonly Color Card = Color.FromArgb(27, 27, 27);
    public static readonly Color CardHover = Color.FromArgb(36, 36, 36);
    public static readonly Color Border = Color.FromArgb(44, 44, 44);
    public static readonly Color Text = Color.FromArgb(236, 236, 236);
    public static readonly Color Muted = Color.FromArgb(150, 150, 150);
    public static readonly Color Green = Color.FromArgb(30, 215, 96);
    public static readonly Color GreenDim = Color.FromArgb(22, 60, 36);
    public static readonly Color Amber = Color.FromArgb(240, 180, 60);
    public static readonly Color AmberDim = Color.FromArgb(64, 48, 18);
    public static readonly Color Red = Color.FromArgb(235, 90, 90);
    public static readonly Color RedDim = Color.FromArgb(66, 26, 26);
    public static readonly Color Control = Color.FromArgb(70, 70, 70);

    public static readonly Font Body = new("Segoe UI", 9.75f);
    public static readonly Font Small = new("Segoe UI", 8.75f);
    public static readonly Font Bold = new("Segoe UI Semibold", 10f);
    public static readonly Font Title = new("Segoe UI Semibold", 13f);
    public static readonly Font Track = new("Segoe UI Semibold", 12.5f);

    private static readonly string IconFamily = PickIconFont();
    public static Font Icons(float size) => new(IconFamily, size);

    // Глифы Segoe Fluent Icons / Segoe MDL2 Assets
    public const string IcoPrev = "\uE892", IcoNext = "\uE893", IcoPlay = "\uE768", IcoPause = "\uE769";
    public const string IcoHeart = "\uEB51", IcoSync = "\uE895", IcoRadio = "\uE7F6", IcoMusic = "\uEC4F";
    public const string IcoTruck = "\uE806", IcoBroadcast = "\uE789", IcoList = "\uE8FD", IcoLive = "\uE93E", IcoSpeakers = "\uE7F5";

    private static string PickIconFont()
    {
        using var fonts = new InstalledFontCollection();
        var names = fonts.Families.Select(f => f.Name).ToHashSet();
        return names.Contains("Segoe Fluent Icons") ? "Segoe Fluent Icons" : "Segoe MDL2 Assets";
    }

    public static GraphicsPath Round(RectangleF r, float radius)
    {
        var p = new GraphicsPath();
        float d = radius * 2;
        if (d <= 0) { p.AddRectangle(r); return p; }
        p.AddArc(r.X, r.Y, d, d, 180, 90);
        p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }

    /// <summary>Иконка приложения: зелёный круг с «волнами» радио.</summary>
    public static Icon AppIcon(int size = 64, bool onAir = false)
    {
        using var bmp = new Bitmap(size, size);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Color.Transparent);
            float s = size;
            using var bg = new SolidBrush(onAir ? Green : Color.FromArgb(40, 40, 40));
            g.FillEllipse(bg, 1, 1, s - 2, s - 2);
            var fg = onAir ? Color.FromArgb(10, 10, 10) : Green;
            using var pen = new Pen(fg, s * 0.075f) { StartCap = LineCap.Round, EndCap = LineCap.Round };
            float c = s / 2;
            g.FillEllipse(new SolidBrush(fg), c - s * 0.08f, c - s * 0.08f, s * 0.16f, s * 0.16f);
            foreach (var rr in new[] { 0.2f, 0.32f })
            {
                float r = s * rr;
                g.DrawArc(pen, c - r, c - r, r * 2, r * 2, -45, 90);
                g.DrawArc(pen, c - r, c - r, r * 2, r * 2, 135, 90);
            }
        }
        return Icon.FromHandle(bmp.GetHicon());
    }
}
