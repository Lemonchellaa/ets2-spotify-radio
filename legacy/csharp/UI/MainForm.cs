using System.Diagnostics;
using System.Runtime.InteropServices;
using Ets2SpotifyRadio.Platform;

namespace Ets2SpotifyRadio.UI;

/// <summary>Главное окно (живёт в трее; закрытие окна только прячет его).</summary>
internal sealed class MainForm : Form
{
    private readonly RadioService _svc;
    private readonly NotifyIcon _tray;
    private readonly Icon _iconIdle = Theme.AppIcon(64), _iconAir = Theme.AppIcon(64, true);
    private bool _exiting;

    private readonly Chip _chipGame = new() { Glyph = Theme.IcoTruck };
    private readonly Chip _chipSpotify = new() { Glyph = Theme.IcoMusic };
    private readonly Chip _chipAir = new() { Glyph = Theme.IcoBroadcast };
    private readonly Chip _chipCabin = new() { Glyph = Theme.IcoSpeakers };
    private readonly Label _cabinLabel = new() { Font = Theme.Small, ForeColor = Theme.Muted, AutoEllipsis = true, TextAlign = ContentAlignment.MiddleLeft };
    private readonly FlatButton _bCabin = new() { Glyph = Theme.IcoSpeakers, Text = "Открыть Cabin Radio" };

    private readonly PictureBox _art = new() { SizeMode = PictureBoxSizeMode.Zoom, BackColor = Color.FromArgb(22, 60, 36) };
    private readonly Label _title = new() { Font = Theme.Track, ForeColor = Theme.Text, AutoEllipsis = true };
    private readonly Label _artist = new() { Font = Theme.Body, ForeColor = Theme.Muted, AutoEllipsis = true };
    private readonly ProgressLine _progress = new();
    private readonly Label _tPos = new() { Font = Theme.Small, ForeColor = Theme.Muted };
    private readonly Label _tDur = new() { Font = Theme.Small, ForeColor = Theme.Muted, TextAlign = ContentAlignment.TopRight };
    private readonly FlatButton _bPrev = new() { Glyph = Theme.IcoPrev, Circle = true };
    private readonly FlatButton _bPlay = new() { Glyph = Theme.IcoPlay, Circle = true, Primary = true };
    private readonly FlatButton _bNext = new() { Glyph = Theme.IcoNext, Circle = true };
    private readonly FlatButton _bLike = new() { Glyph = Theme.IcoHeart, Circle = true };

    private readonly Panel _stationList = new() { AutoScroll = true, BackColor = Theme.Card };
    private readonly FlatButton _bSync = new() { Glyph = Theme.IcoSync, Text = "Синхронизировать" };

    private readonly ToggleSwitch _tAutostart = new() { Text = "Запускаться вместе с ETS2" };
    private readonly ToggleSwitch _tPauseExit = new() { Text = "Пауза Spotify при выходе из игры" };
    private readonly ToggleSwitch _tOnlyGame = new() { Text = "Глушить колонки Spotify (звук только в игре)" };
    private readonly ToggleSwitch _tShuffle = new() { Text = "Перемешивать треки" };
    private readonly ToggleSwitch _tRadioOff = new() { Text = "Пауза, когда радио в кабине выключено" };
    private readonly ToggleSwitch _tHotkeys = new() { Text = "Горячие клавиши Ctrl+Alt+← → L P" };
    private readonly ComboBox _bitrate = new() { DropDownStyle = ComboBoxStyle.DropDownList, FlatStyle = FlatStyle.Flat, BackColor = Theme.CardHover, ForeColor = Theme.Text };

    private readonly Label _accountLabel = new() { Font = Theme.Body, ForeColor = Theme.Text, AutoSize = false, TextAlign = ContentAlignment.MiddleLeft };
    private readonly TextBox _clientId = new() { BorderStyle = BorderStyle.FixedSingle, BackColor = Theme.CardHover, ForeColor = Theme.Text, Font = Theme.Body, PlaceholderText = "Client ID из developer.spotify.com" };
    private readonly FlatButton _bLogin = new() { Primary = true, Text = "Войти в Spotify" };
    private readonly LinkLabel _help = new() { Text = "Как получить Client ID", LinkColor = Theme.Green, ActiveLinkColor = Theme.Green, Font = Theme.Small, AutoSize = true };
    private readonly Label _status = new() { Font = Theme.Small, ForeColor = Theme.Muted, AutoEllipsis = true };

    private readonly Hotkeys _hotkeys = new();
    private readonly System.Windows.Forms.Timer _ui = new() { Interval = 500 };
    private string? _artUrl;
    private DateTime _nowStamp;
    private bool _loading;

    public MainForm(RadioService svc)
    {
        _svc = svc;
        AutoScaleDimensions = new SizeF(96, 96);
        AutoScaleMode = AutoScaleMode.Dpi;
        Text = "ETS2 Spotify Radio";
        Icon = _iconIdle;
        BackColor = Theme.Bg;
        ForeColor = Theme.Text;
        Font = Theme.Body;
        FormBorderStyle = FormBorderStyle.FixedSingle;
        MaximizeBox = false;
        StartPosition = FormStartPosition.CenterScreen;
        ClientSize = new Size(836, 712);

        BuildHeader();
        BuildNowPlaying();
        BuildStations();
        BuildSettings();
        _status.SetBounds(18, 684, 800, 20);
        Controls.Add(_status);

        _tray = new NotifyIcon { Icon = _iconIdle, Text = "ETS2 Spotify Radio", Visible = true };
        var menu = new ContextMenuStrip { Renderer = new ToolStripProfessionalRenderer(new DarkColors()), ForeColor = Theme.Text, BackColor = Theme.Card };
        menu.Items.Add("Открыть", null, (_, _) => ShowWindow());
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add("Пауза / продолжить", null, (_, _) => _ = _svc.PlayPauseAsync());
        menu.Items.Add("Следующий трек", null, (_, _) => _ = _svc.NextAsync());
        menu.Items.Add("В любимые", null, (_, _) => _ = _svc.LikeAsync());
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add("Выход", null, (_, _) => ExitApp());
        _tray.ContextMenuStrip = menu;
        _tray.DoubleClick += (_, _) => ShowWindow();
        _tray.MouseClick += (_, e) => { if (e.Button == MouseButtons.Left) ShowWindow(); };

        _hotkeys.Pressed += a => _ = a switch
        {
            Hotkeys.HotkeyAction.Next => _svc.NextAsync(),
            Hotkeys.HotkeyAction.Previous => _svc.PreviousAsync(),
            Hotkeys.HotkeyAction.Like => _svc.LikeAsync(),
            _ => _svc.PlayPauseAsync(),
        };
        _hotkeys.Enable(_svc.Config.Hotkeys);

        _svc.Changed += () => { if (IsHandleCreated) BeginInvoke(RefreshUi); };
        _svc.Notify += msg =>
        {
            if (!IsHandleCreated) return;
            BeginInvoke(() =>
            {
                _tray.BalloonTipTitle = "ETS2 Spotify Radio";
                _tray.BalloonTipText = msg;
                _tray.ShowBalloonTip(2500);
            });
        };
        _ui.Tick += (_, _) => TickProgress();
        _ui.Start();

        LoadSettings();
        RebuildStations();
        RefreshUi();
    }

    // ───────────────────────── построение ─────────────────────────

    private void BuildHeader()
    {
        var logo = new PictureBox { Image = _iconAir.ToBitmap(), SizeMode = PictureBoxSizeMode.Zoom };
        logo.SetBounds(18, 14, 28, 28);
        var title = new Label { Text = "ETS2 Spotify Radio", Font = Theme.Title, ForeColor = Theme.Text, AutoSize = true };
        title.Location = new Point(54, 15);
        Controls.Add(logo);
        Controls.Add(title);
        _chipGame.Location = new Point(18, 56);
        _chipSpotify.Location = new Point(200, 56);
        _chipAir.Location = new Point(400, 56);
        _chipCabin.Location = new Point(600, 56);
        Controls.AddRange([_chipGame, _chipSpotify, _chipAir, _chipCabin]);
    }

    private void BuildNowPlaying()
    {
        var card = new CardPanel();
        card.SetBounds(18, 96, 300, 352);
        var cap = new Label { Text = "Сейчас в эфире", Font = Theme.Small, ForeColor = Theme.Muted, AutoSize = true, Location = new Point(16, 12) };
        _art.SetBounds(75, 36, 150, 150);
        _art.Paint += (_, e) =>
        {
            if (_art.Image != null) return;
            using var f = Theme.Icons(28);
            TextRenderer.DrawText(e.Graphics, Theme.IcoMusic, f, _art.ClientRectangle, Theme.Green,
                TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
        };
        _title.SetBounds(16, 196, 268, 28);
        _artist.SetBounds(16, 224, 268, 22);
        _progress.SetBounds(16, 256, 268, 6);
        _tPos.SetBounds(16, 264, 60, 18);
        _tDur.SetBounds(224, 264, 60, 18);
        _bPrev.SetBounds(46, 292, 44, 44);
        _bPlay.SetBounds(100, 288, 52, 52);
        _bNext.SetBounds(162, 292, 44, 44);
        _bLike.SetBounds(216, 292, 44, 44);
        _bPrev.Click += (_, _) => _ = _svc.PreviousAsync();
        _bNext.Click += (_, _) => _ = _svc.NextAsync();
        _bPlay.Click += (_, _) => _ = _svc.PlayPauseAsync();
        _bLike.Click += (_, _) => _ = _svc.LikeAsync();
        card.Controls.AddRange([cap, _art, _title, _artist, _progress, _tPos, _tDur, _bPrev, _bPlay, _bNext, _bLike]);
        Controls.Add(card);
    }

    private void BuildStations()
    {
        var card = new CardPanel();
        card.SetBounds(332, 96, 486, 352);
        var cap = new Label { Text = "Станции в радио ETS2", Font = Theme.Bold, ForeColor = Theme.Text, AutoSize = true, Location = new Point(16, 16) };
        _bSync.SetBounds(296, 10, 176, 32);
        _bSync.Click += async (_, _) => await SyncStationsAsync();
        _stationList.SetBounds(2, 52, 482, 294);
        card.Controls.AddRange([cap, _bSync, _stationList]);
        Controls.Add(card);
    }

    private void BuildSettings()
    {
        var card = new CardPanel();
        card.SetBounds(18, 462, 800, 214);

        int y = 14;
        var col1 = new[] { _tAutostart, _tOnlyGame, _tRadioOff };
        var col2 = new[] { _tPauseExit, _tShuffle, _tHotkeys };
        for (int i = 0; i < 3; i++)
        {
            col1[i].SetBounds(16, y + i * 30, 380, 24);
            col2[i].SetBounds(410, y + i * 30, 380, 24);
        }
        card.Controls.AddRange(col1);
        card.Controls.AddRange(col2);

        var line = new Label { BackColor = Theme.Border };
        line.SetBounds(16, 108, 768, 1);
        _accountLabel.SetBounds(16, 120, 120, 30);
        _clientId.SetBounds(140, 124, 300, 26);
        _bLogin.SetBounds(452, 120, 160, 32);
        _help.Location = new Point(624, 128);
        var br = new Label { Text = "Битрейт:", ForeColor = Theme.Muted, AutoSize = true, Location = new Point(16, 152) };
        _bitrate.Items.AddRange(["128", "192", "256", "320"]);
        _bitrate.SetBounds(80, 148, 70, 24);
        var kbps = new Label { Text = "кбит/с", ForeColor = Theme.Muted, AutoSize = true, Location = new Point(156, 152) };
        var line2 = new Label { BackColor = Theme.Border };
        line2.SetBounds(16, 176, 768, 1);
        _cabinLabel.SetBounds(16, 180, 560, 30);
        _bCabin.SetBounds(600, 180, 184, 30);
        _bCabin.Click += (_, _) => _svc.OpenCabinRadio();
        card.Controls.AddRange([line, _accountLabel, _clientId, _bLogin, _help, br, _bitrate, kbps, line2, _cabinLabel, _bCabin]);
        Controls.Add(card);

        _bLogin.Click += async (_, _) => await LoginOrLogoutAsync();
        _help.LinkClicked += (_, _) => ShowHelp();
        foreach (var t in new[] { _tAutostart, _tPauseExit, _tOnlyGame, _tShuffle, _tRadioOff, _tHotkeys })
            t.CheckedChanged += (_, _) => SaveSettings();
        _bitrate.SelectedIndexChanged += (_, _) => SaveSettings();
    }

    // ───────────────────────── настройки ─────────────────────────

    private void LoadSettings()
    {
        _loading = true;
        var c = _svc.Config;
        _tAutostart.Checked = c.StartWithWindows;
        _tPauseExit.Checked = c.PauseOnGameExit;
        _tOnlyGame.Checked = c.OnlyInGame;
        _tShuffle.Checked = c.Shuffle;
        _tRadioOff.Checked = c.PauseWhenRadioOff;
        _tHotkeys.Checked = c.Hotkeys;
        _bitrate.SelectedItem = c.Bitrate.ToString();
        if (_bitrate.SelectedIndex < 0) _bitrate.SelectedItem = "320";
        _clientId.Text = c.ClientId;
        _loading = false;
    }

    private void SaveSettings()
    {
        if (_loading) return;
        var c = _svc.Config;
        bool bitrateChanged = c.Bitrate.ToString() != (string?)_bitrate.SelectedItem;
        c.StartWithWindows = _tAutostart.Checked;
        c.PauseOnGameExit = _tPauseExit.Checked;
        c.OnlyInGame = _tOnlyGame.Checked;
        c.Shuffle = _tShuffle.Checked;
        c.PauseWhenRadioOff = _tRadioOff.Checked;
        c.Hotkeys = _tHotkeys.Checked;
        c.LaunchSpotifastWithGame = _tAutostart.Checked;
        if (int.TryParse((string?)_bitrate.SelectedItem, out var b)) c.Bitrate = b;
        c.Save();
        try { Autostart.Set(c.StartWithWindows); } catch (Exception ex) { _svc.SetStatus($"Автозапуск: {ex.Message}"); }
        _hotkeys.Enable(c.Hotkeys);
        _svc.ApplyOnlyInGame();
        if (bitrateChanged)
        {
            _svc.SyncGameStations();
            _svc.SetStatus("Битрейт применится со следующего включения радио.");
        }
    }

    private async Task LoginOrLogoutAsync()
    {
        if (_svc.Api.IsSignedIn)
        {
            _svc.Api.Logout();
            RefreshUi();
            return;
        }
        var id = _clientId.Text.Trim();
        if (id.Length < 20)
        {
            _svc.SetStatus("Вставь Client ID (32 символа) из Spotify Developer Dashboard.");
            return;
        }
        _svc.Config.ClientId = id;
        _svc.Config.Save();
        _bLogin.Enabled = false;
        _svc.SetStatus("Открыл браузер — подтверди доступ в Spotify…");
        try
        {
            await _svc.Api.LoginAsync(CancellationToken.None);
            _svc.SetStatus("Вход выполнен. Загружаю плейлисты…");
            await SyncStationsAsync();
        }
        catch (Exception ex) { _svc.SetStatus(ex.Message); }
        finally { _bLogin.Enabled = true; RefreshUi(); }
    }

    private async Task SyncStationsAsync()
    {
        if (!_svc.Api.IsSignedIn)
        {
            _svc.SyncGameStations();
            _svc.SetStatus("Без входа в Spotify доступна только станция «Spotify Live». Войди, чтобы добавить плейлисты.");
            return;
        }
        _bSync.Enabled = false;
        try
        {
            await _svc.RefreshStationsAsync();
            RebuildStations();
        }
        catch (Exception ex) { _svc.SetStatus(ex.Message); }
        finally { _bSync.Enabled = true; }
    }

    private void ShowHelp()
    {
        const string text =
            "1. Открой developer.spotify.com/dashboard и войди своим аккаунтом (нужен Premium).\n" +
            "2. Нажми «Create app». Название любое, например «ETS2 Radio».\n" +
            "3. Redirect URI: http://127.0.0.1:8989/login  (тот же, что у Spotifast — один Client ID подойдёт обоим).\n" +
            "4. Отметь «Web API», сохрани.\n" +
            "5. Скопируй Client ID из настроек приложения и вставь сюда, затем «Войти в Spotify».\n\n" +
            "Открыть Spotify Developer Dashboard?";
        if (MessageBox.Show(this, text, "Как получить Client ID", MessageBoxButtons.YesNo, MessageBoxIcon.Information) == DialogResult.Yes)
            Process.Start(new ProcessStartInfo("https://developer.spotify.com/dashboard") { UseShellExecute = true });
    }

    // ───────────────────────── обновление UI ─────────────────────────

    private void RebuildStations()
    {
        _stationList.SuspendLayout();
        foreach (Control c in _stationList.Controls) c.Dispose();
        _stationList.Controls.Clear();
        int y = 0;
        foreach (var st in _svc.Config.Stations)
        {
            var row = new StationRow(st) { Width = _stationList.ClientSize.Width - (_svc.Config.Stations.Count > 7 ? SystemInformation.VerticalScrollBarWidth : 0) };
            row.Top = y;
            row.Anchor = AnchorStyles.Left | AnchorStyles.Top | AnchorStyles.Right;
            row.Toggled += _ =>
            {
                _svc.Config.Save();
                _svc.SyncGameStations();
            };
            _stationList.Controls.Add(row);
            y += row.Height;
        }
        _stationList.ResumeLayout();
    }

    private void RefreshUi()
    {
        var game = _svc.GameRunning;
        _chipGame.Set(game ? "ETS2 запущена" : "ETS2 не запущена", game ? Theme.GreenDim : Theme.CardHover, game ? Theme.Green : Theme.Muted);
        _chipGame.Left = 18;

        if (!_svc.Api.IsSignedIn)
            _chipSpotify.Set("Spotify: войди в аккаунт", Theme.AmberDim, Theme.Amber);
        else if (_svc.PlayerRunning)
            _chipSpotify.Set("Spotifast подключён", Theme.GreenDim, Theme.Green);
        else
            _chipSpotify.Set("Spotifast не запущен", Theme.CardHover, Theme.Muted);
        _chipSpotify.Left = _chipGame.Right + 8;

        if (!_svc.ServerOk)
            _chipAir.Set($"Эфир: порт {_svc.Config.Port} занят", Theme.RedDim, Theme.Red);
        else if (_svc.Listeners > 0)
            _chipAir.Set($"В эфире · слушателей: {_svc.Listeners}", Theme.GreenDim, Theme.Green);
        else
            _chipAir.Set($"Эфир ждёт · :{_svc.Config.Port}", Theme.CardHover, Theme.Muted);
        _chipAir.Left = _chipSpotify.Right + 8;
        RefreshCabin(game);

        var icon = _svc.Listeners > 0 ? _iconAir : _iconIdle;
        if (_tray.Icon != icon) _tray.Icon = icon;

        var now = _svc.Now;
        var station = _svc.Config.Stations.FirstOrDefault(s => s.Key == _svc.ActiveStationKey);
        if (now != null && !string.IsNullOrEmpty(now.Title))
        {
            _title.Text = now.Title;
            _artist.Text = station != null ? $"{now.Artists} · {station.Name}" : now.Artists;
            _bPlay.Glyph = now.IsPlaying ? Theme.IcoPause : Theme.IcoPlay;
            _nowStamp = DateTime.UtcNow;
            LoadArt(now.AlbumArtUrl);
            _tray.Text = Trim($"{now.Title} — {now.Artists}", 63);
        }
        else
        {
            _title.Text = _svc.Api.IsSignedIn ? "Тишина в эфире" : "Spotify не подключён";
            _artist.Text = _svc.Api.IsSignedIn ? "Выбери станцию «Spotify · …» в радио кабины" : "Вставь Client ID ниже и войди";
            _bPlay.Glyph = Theme.IcoPlay;
            LoadArt(null);
            _tray.Text = "ETS2 Spotify Radio";
        }
        _bPlay.Invalidate();
        TickProgress();

        foreach (StationRow row in _stationList.Controls)
            row.Active = row.Station.Key == _svc.ActiveStationKey && _svc.Listeners > 0;

        bool signed = _svc.Api.IsSignedIn;
        _accountLabel.Text = signed ? "Spotify: вход выполнен" : "Spotify Client ID:";
        _accountLabel.Width = signed ? 300 : 120;
        _clientId.Visible = !signed;
        _bLogin.Text = signed ? "Выйти" : "Войти в Spotify";
        _bLogin.Primary = !signed;
        _bLogin.Invalidate();
        _help.Visible = !signed;
        _status.Text = _svc.Status;
    }

    private void RefreshCabin(bool game)
    {
        var c = _svc.Cabin;
        if (c == null || !c.PluginInstalled)
        {
            _chipCabin.Set("Cabin Radio не найден", Theme.CardHover, Theme.Muted);
            _cabinLabel.Text = "Cabin Radio не установлен: станция звучит как обычное радио игры, без 3D-акустики кабины.";
            _cabinLabel.ForeColor = Theme.Muted;
        }
        else if (c.DspActive)
        {
            var cam = c.Camera == "exterior" ? "внешняя камера" : "салон";
            _chipCabin.Set($"Cabin Radio 3D · {cam}", Theme.GreenDim, Theme.Green);
            _cabinLabel.Text = "Cabin Radio обрабатывает станцию: динамики кабины, поворот головы, внешняя камера, окна.";
            _cabinLabel.ForeColor = Theme.Text;
        }
        else if (game)
        {
            _chipCabin.Set("Cabin Radio: DSP не подключён", Theme.AmberDim, Theme.Amber);
            _cabinLabel.Text = "Плагин Cabin Radio есть, но в игре не активен. Открой Cabin Radio и нажми «Запуск / Подключить DSP».";
            _cabinLabel.ForeColor = Theme.Amber;
        }
        else
        {
            _chipCabin.Set("Cabin Radio готов", Theme.CardHover, Theme.Muted);
            _cabinLabel.Text = "Плагин Cabin Radio установлен: 3D-звук кабины включится вместе с игрой.";
            _cabinLabel.ForeColor = Theme.Muted;
        }
        if (c is { MusicIntegrationOn: true })
        {
            _cabinLabel.Text = "В Cabin Radio включена своя интеграция с музыкой: она приглушает радио игры и станцию Spotify. Выключи её в Cabin Radio.";
            _cabinLabel.ForeColor = Theme.Amber;
        }
        _bCabin.Visible = c?.LauncherPath != null;
        _chipCabin.Left = _chipAir.Right + 8;
    }

    private void TickProgress()
    {
        var now = _svc.Now;
        if (now == null || now.DurationMs <= 0)
        {
            _progress.Value = 0; _progress.Invalidate();
            _tPos.Text = _tDur.Text = "";
            return;
        }
        int pos = now.ProgressMs + (now.IsPlaying ? (int)(DateTime.UtcNow - _nowStamp).TotalMilliseconds : 0);
        pos = Math.Min(pos, now.DurationMs);
        _progress.Value = pos / (float)now.DurationMs;
        _progress.Invalidate();
        _tPos.Text = Fmt(pos);
        _tDur.Text = Fmt(now.DurationMs);
    }

    private async void LoadArt(string? url)
    {
        if (url == _artUrl) return;
        _artUrl = url;
        var old = _art.Image;
        _art.Image = null;
        old?.Dispose();
        if (url == null) return;
        try
        {
            using var http = new HttpClient();
            var bytes = await http.GetByteArrayAsync(url);
            if (url != _artUrl) return;
            using var ms = new MemoryStream(bytes);
            _art.Image = Image.FromStream(ms);
        }
        catch { }
    }

    private static string Fmt(int ms) => $"{ms / 60000}:{ms / 1000 % 60:00}";
    private static string Trim(string s, int max) => s.Length <= max ? s : s[..(max - 1)] + "…";

    // ───────────────────────── окно / трей ─────────────────────────

    public void ShowWindow()
    {
        Show();
        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
        Activate();
        _svc.UiVisible = true;
        RefreshUi();
    }

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        int dark = 1;
        DwmSetWindowAttribute(Handle, 20, ref dark, sizeof(int)); // тёмный заголовок окна
    }

    protected override void OnVisibleChanged(EventArgs e)
    {
        base.OnVisibleChanged(e);
        _svc.UiVisible = Visible;
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        if (!_exiting && e.CloseReason == CloseReason.UserClosing)
        {
            e.Cancel = true;
            Hide();
            return;
        }
        base.OnFormClosing(e);
    }

    private void ExitApp()
    {
        _exiting = true;
        _tray.Visible = false;
        _hotkeys.Dispose();
        _svc.Dispose();
        Application.Exit();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) { _tray.Dispose(); _ui.Dispose(); }
        base.Dispose(disposing);
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);

    private sealed class DarkColors : ProfessionalColorTable
    {
        public override Color MenuItemSelected => Theme.CardHover;
        public override Color MenuItemBorder => Theme.Border;
        public override Color MenuBorder => Theme.Border;
        public override Color ToolStripDropDownBackground => Theme.Card;
        public override Color ImageMarginGradientBegin => Theme.Card;
        public override Color ImageMarginGradientMiddle => Theme.Card;
        public override Color ImageMarginGradientEnd => Theme.Card;
        public override Color SeparatorDark => Theme.Border;
        public override Color SeparatorLight => Theme.Border;
    }
}
