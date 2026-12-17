using System.Drawing.Drawing2D;

namespace Ets2SpotifyRadio.UI;

/// <summary>Переключатель в стиле Spotify.</summary>
internal sealed class ToggleSwitch : CheckBox
{
    public ToggleSwitch()
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.SupportsTransparentBackColor, true);
        AutoSize = false;
        Cursor = Cursors.Hand;
        ForeColor = Theme.Text;
        Font = Theme.Body;
        BackColor = Color.Transparent;
        Height = 24;
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.Clear(Parent?.BackColor ?? Theme.Card);
        float h = 18, w = 34, y = (Height - h) / 2f;
        using (var path = Theme.Round(new RectangleF(1, y, w, h), h / 2))
        using (var b = new SolidBrush(Checked ? Theme.Green : Theme.Control))
            g.FillPath(b, path);
        float k = h - 6;
        float x = Checked ? w + 1 - k - 3 : 4;
        using (var kb = new SolidBrush(Checked ? Color.FromArgb(12, 12, 12) : Theme.Text))
            g.FillEllipse(kb, x, y + 3, k, k);
        if (!string.IsNullOrEmpty(Text))
            TextRenderer.DrawText(g, Text, Font, new Rectangle((int)w + 10, 0, Width - (int)w - 10, Height), ForeColor,
                TextFormatFlags.VerticalCenter | TextFormatFlags.Left | TextFormatFlags.EndEllipsis);
    }
}

/// <summary>Плашка статуса: «ETS2 запущена», «Эфир …».</summary>
internal sealed class Chip : Control
{
    public string Glyph { get; set; } = "";
    public Color Fill { get; set; } = Theme.GreenDim;
    public Color Ink { get; set; } = Theme.Green;

    public Chip()
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
        Font = Theme.Small;
        Height = 26;
    }

    public void Set(string text, Color fill, Color ink)
    {
        Text = text; Fill = fill; Ink = ink;
        using var g = CreateGraphics();
        Width = TextRenderer.MeasureText(text, Font).Width + 40;
        Invalidate();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.Clear(Parent?.BackColor ?? Theme.Bg);
        using (var path = Theme.Round(new RectangleF(0.5f, 0.5f, Width - 1, Height - 1), 7))
        using (var b = new SolidBrush(Fill))
            g.FillPath(b, path);
        using var icons = Theme.Icons(9.5f);
        TextRenderer.DrawText(g, Glyph, icons, new Rectangle(8, 0, 20, Height), Ink, TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
        TextRenderer.DrawText(g, Text, Font, new Rectangle(28, 0, Width - 30, Height), Ink, TextFormatFlags.VerticalCenter | TextFormatFlags.Left);
    }
}

/// <summary>Круглая кнопка-иконка или плоская кнопка с текстом.</summary>
internal sealed class FlatButton : Control
{
    private bool _hover, _down;
    public string Glyph { get; set; } = "";
    public bool Primary { get; set; }
    public bool Circle { get; set; }

    public FlatButton()
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
        Cursor = Cursors.Hand;
        Font = Theme.Body;
        ForeColor = Theme.Text;
    }

    protected override void OnMouseEnter(EventArgs e) { _hover = true; Invalidate(); base.OnMouseEnter(e); }
    protected override void OnMouseLeave(EventArgs e) { _hover = false; _down = false; Invalidate(); base.OnMouseLeave(e); }
    protected override void OnMouseDown(MouseEventArgs e) { _down = true; Invalidate(); base.OnMouseDown(e); }
    protected override void OnMouseUp(MouseEventArgs e) { _down = false; Invalidate(); base.OnMouseUp(e); }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.Clear(Parent?.BackColor ?? Theme.Card);
        var r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
        if (_down) r.Inflate(-1, -1);
        Color fill = Primary ? (_hover ? Color.FromArgb(60, 230, 120) : Theme.Green)
                             : (_hover ? Theme.CardHover : Parent?.BackColor ?? Theme.Card);
        using (var path = Circle ? Ellipse(r) : Theme.Round(r, 8))
        {
            using var b = new SolidBrush(fill);
            g.FillPath(b, path);
            if (!Primary) { using var p = new Pen(Theme.Border); g.DrawPath(p, path); }
        }
        var ink = Primary ? Color.FromArgb(10, 10, 10) : Enabled ? ForeColor : Theme.Muted;
        if (string.IsNullOrEmpty(Text))
        {
            using var f = Theme.Icons(Circle ? Height * 0.3f : 11f);
            TextRenderer.DrawText(g, Glyph, f, ClientRectangle, ink, TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
        }
        else
        {
            int x = 12;
            if (!string.IsNullOrEmpty(Glyph))
            {
                using var f = Theme.Icons(10f);
                TextRenderer.DrawText(g, Glyph, f, new Rectangle(8, 0, 20, Height), ink, TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
                x = 30;
            }
            TextRenderer.DrawText(g, Text, Font, new Rectangle(x, 0, Width - x - 8, Height), ink, TextFormatFlags.VerticalCenter | TextFormatFlags.Left);
        }
    }

    private static GraphicsPath Ellipse(RectangleF r)
    {
        var p = new GraphicsPath();
        p.AddEllipse(r);
        return p;
    }
}

/// <summary>Панель-карточка со скруглёнными углами и тонкой рамкой.</summary>
internal class CardPanel : Panel
{
    public CardPanel()
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        BackColor = Theme.Card;
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.Clear(Parent?.BackColor ?? Theme.Bg);
        using var path = Theme.Round(new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f), 12);
        using var b = new SolidBrush(BackColor);
        g.FillPath(b, path);
        using var p = new Pen(Theme.Border);
        g.DrawPath(p, path);
    }
}

/// <summary>Полоска прогресса трека.</summary>
internal sealed class ProgressLine : Control
{
    public float Value { get; set; }

    public ProgressLine()
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
        Height = 6;
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.Clear(Parent?.BackColor ?? Theme.Card);
        using (var path = Theme.Round(new RectangleF(0, 1, Width, 4), 2))
        using (var b = new SolidBrush(Theme.Control)) g.FillPath(b, path);
        float w = Math.Clamp(Value, 0, 1) * Width;
        if (w > 3)
        {
            using var path = Theme.Round(new RectangleF(0, 1, w, 4), 2);
            using var b = new SolidBrush(Theme.Green);
            g.FillPath(b, path);
        }
    }
}

/// <summary>Строка станции: значок, название, число треков, переключатель «показывать в игре».</summary>
internal sealed class StationRow : Panel
{
    private readonly ToggleSwitch _toggle = new() { Width = 40 };
    private bool _active;
    public StationConfig Station { get; }
    public event Action<StationRow>? Toggled;

    public StationRow(StationConfig st)
    {
        Station = st;
        Height = 38;
        BackColor = Theme.Card;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        _toggle.Checked = st.Enabled;
        _toggle.Anchor = AnchorStyles.Right | AnchorStyles.Top;
        _toggle.CheckedChanged += (_, _) => { Station.Enabled = _toggle.Checked; Toggled?.Invoke(this); };
        Controls.Add(_toggle);
    }

    public bool Active
    {
        get => _active;
        set { if (_active != value) { _active = value; Invalidate(); } }
    }

    protected override void OnLayout(LayoutEventArgs e)
    {
        base.OnLayout(e);
        _toggle.SetBounds(Width - 52, (Height - 24) / 2, 40, 24);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        g.Clear(_active ? Color.FromArgb(24, 40, 30) : BackColor);
        _toggle.BackColor = _active ? Color.FromArgb(24, 40, 30) : BackColor;
        using (var p = new Pen(Theme.Border)) g.DrawLine(p, 12, 0, Width - 12, 0);
        string glyph = Station.Key == "live" ? Theme.IcoLive : Station.Key == "liked" ? Theme.IcoHeart : Theme.IcoList;
        if (_active) glyph = Theme.IcoBroadcast;
        using (var f = Theme.Icons(11f))
            TextRenderer.DrawText(g, glyph, f, new Rectangle(12, 0, 22, Height), _active ? Theme.Green : Theme.Muted,
                TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
        string count = Station.Tracks >= 0 ? Station.Tracks.ToString() : Station.Key == "live" ? "что играет сейчас" : "";
        int countW = TextRenderer.MeasureText(count, Theme.Small).Width;
        TextRenderer.DrawText(g, count, Theme.Small, new Rectangle(Width - 60 - countW, 0, countW + 4, Height), Theme.Muted,
            TextFormatFlags.VerticalCenter | TextFormatFlags.Right);
        TextRenderer.DrawText(g, Station.Name, _active ? Theme.Bold : Theme.Body,
            new Rectangle(42, 0, Width - 42 - 70 - countW, Height), Station.Enabled ? Theme.Text : Theme.Muted,
            TextFormatFlags.VerticalCenter | TextFormatFlags.Left | TextFormatFlags.EndEllipsis);
    }
}
