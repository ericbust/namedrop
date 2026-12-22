using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using System.Windows.Threading;

namespace NamedropSetup
{
    public class Wizard : Window
    {
        private enum WizardPage
        {
            Detecting,
            DetectError,
            Maintenance,
            NotInstalledNotice,
            Configure,
            UninstallConfirm,
            Progress,
            Failure,
            Success
        }

        private sealed class HostMeta
        {
            public readonly string Id;
            public readonly string Name;
            public readonly string Description;
            public readonly string NextStep;

            public HostMeta(string id, string name, string description, string nextStep)
            {
                Id = id;
                Name = name;
                Description = description;
                NextStep = nextStep;
            }
        }

        private sealed class AgentMeta
        {
            public readonly string Id;
            public readonly string Name;

            public AgentMeta(string id, string name)
            {
                Id = id;
                Name = name;
            }
        }

        private sealed class DetectInfo
        {
            public string Version;
            public bool Installed;
            public string Dest;
            public HashSet<string> Hosts;
            public HashSet<string> Registered;

            public DetectInfo()
            {
                Version = string.Empty;
                Installed = false;
                Dest = string.Empty;
                Hosts = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                Registered = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            }

            public bool IsHostDetected(string id)
            {
                return Hosts.Contains(id);
            }

            public bool IsRegistered(string id)
            {
                return Registered.Contains(id);
            }

            public static DetectInfo Parse(string json)
            {
                if (string.IsNullOrWhiteSpace(json))
                {
                    throw new InvalidOperationException("Setup detection returned empty output.");
                }

                string cleaned = json.Trim().TrimStart('\uFEFF');
                var serializer = new JavaScriptSerializer();
                object raw = serializer.DeserializeObject(cleaned);
                var dict = raw as Dictionary<string, object>;
                if (dict == null)
                {
                    throw new InvalidOperationException("Setup detection returned an unexpected JSON format.");
                }

                var normalized = new Dictionary<string, object>(StringComparer.OrdinalIgnoreCase);
                foreach (KeyValuePair<string, object> kv in dict)
                {
                    if (kv.Key != null)
                    {
                        normalized[kv.Key] = kv.Value;
                    }
                }

                var info = new DetectInfo();
                info.Version = ReadString(normalized, "version");
                info.Installed = ReadBool(normalized, "installed");
                info.Dest = ReadString(normalized, "dest");
                ReadStringSet(normalized, "hosts", info.Hosts);
                ReadStringSet(normalized, "registered", info.Registered);
                return info;
            }

            private static string ReadString(Dictionary<string, object> map, string key)
            {
                object value;
                if (!map.TryGetValue(key, out value) || value == null)
                {
                    return string.Empty;
                }
                return Convert.ToString(value).Trim();
            }

            private static bool ReadBool(Dictionary<string, object> map, string key)
            {
                object value;
                if (!map.TryGetValue(key, out value) || value == null)
                {
                    return false;
                }
                if (value is bool)
                {
                    return (bool)value;
                }
                bool parsed;
                if (bool.TryParse(Convert.ToString(value), out parsed))
                {
                    return parsed;
                }
                return false;
            }

            private static void ReadStringSet(Dictionary<string, object> map, string key, HashSet<string> target)
            {
                object value;
                if (!map.TryGetValue(key, out value) || value == null)
                {
                    return;
                }
                if (value is string)
                {
                    string single = ((string)value).Trim();
                    if (single.Length > 0)
                    {
                        target.Add(single.ToLowerInvariant());
                    }
                    return;
                }
                var enumerable = value as IEnumerable;
                if (enumerable == null)
                {
                    return;
                }
                foreach (object item in enumerable)
                {
                    if (item == null)
                    {
                        continue;
                    }
                    string s = Convert.ToString(item).Trim();
                    if (s.Length > 0)
                    {
                        target.Add(s.ToLowerInvariant());
                    }
                }
            }
        }

        private sealed class Palette
        {
            public readonly bool HighContrast;

            public readonly Brush WindowBg;
            public readonly Brush HeaderBg;
            public readonly Brush FooterBg;
            public readonly Brush CardBg;
            public readonly Brush CardHoverBg;
            public readonly Brush CardBorder;
            public readonly Brush CardHoverBorder;
            public readonly Brush Divider;
            public readonly Brush SurfaceMuted;

            public readonly Brush TextPrimary;
            public readonly Brush TextSecondary;
            public readonly Brush TextMuted;

            public readonly Brush Accent;
            public readonly Brush AccentHover;
            public readonly Brush AccentPressed;
            public readonly Brush AccentSoftBg;
            public readonly Brush AccentText;
            public readonly Brush FocusRing;

            public readonly Brush RegisteredCardBg;
            public readonly Brush RegisteredCardBorder;
            public readonly Brush RegisteredCheckBg;
            public readonly Brush RegisteredBadgeBg;
            public readonly Brush RegisteredBadgeFg;

            public readonly Brush Success;
            public readonly Brush SuccessSoftBg;
            public readonly Brush SuccessBorder;
            public readonly Brush SuccessBadgeBg;
            public readonly Brush SuccessBadgeFg;

            public readonly Brush Warning;
            public readonly Brush WarningSoftBg;
            public readonly Brush WarningBorder;

            public readonly Brush Danger;
            public readonly Brush DangerHover;
            public readonly Brush DangerPressed;
            public readonly Brush DangerSoftBg;
            public readonly Brush DangerBorder;
            public readonly Brush DangerText;

            public readonly Brush NeutralBadgeBg;
            public readonly Brush NeutralBadgeFg;

            public readonly Brush SecondaryBtnBg;
            public readonly Brush SecondaryBtnHoverBg;
            public readonly Brush SecondaryBtnPressedBg;
            public readonly Brush SecondaryBtnBorder;
            public readonly Brush SecondaryBtnHoverBorder;

            public readonly Brush DisabledBtnBg;
            public readonly Brush DisabledBtnFg;
            public readonly Brush DisabledBtnBorder;
            public readonly Brush CheckboxBorder;
            public readonly Brush ProgressTrack;
            public readonly Brush CodeBg;

            public Palette(bool highContrast)
            {
                HighContrast = highContrast;

                if (highContrast)
                {
                    WindowBg = SystemColors.WindowBrush;
                    HeaderBg = SystemColors.WindowBrush;
                    FooterBg = SystemColors.WindowBrush;
                    CardBg = SystemColors.WindowBrush;
                    CardHoverBg = SystemColors.WindowBrush;
                    CardBorder = SystemColors.WindowTextBrush;
                    CardHoverBorder = SystemColors.HighlightBrush;
                    Divider = SystemColors.WindowTextBrush;
                    SurfaceMuted = SystemColors.WindowBrush;

                    TextPrimary = SystemColors.WindowTextBrush;
                    TextSecondary = SystemColors.WindowTextBrush;
                    TextMuted = SystemColors.WindowTextBrush;

                    Accent = SystemColors.HighlightBrush;
                    AccentHover = SystemColors.HighlightBrush;
                    AccentPressed = SystemColors.HighlightBrush;
                    AccentSoftBg = SystemColors.WindowBrush;
                    AccentText = SystemColors.HighlightTextBrush;
                    FocusRing = SystemColors.HighlightBrush;

                    RegisteredCardBg = SystemColors.WindowBrush;
                    RegisteredCardBorder = SystemColors.WindowTextBrush;
                    RegisteredCheckBg = SystemColors.HighlightBrush;
                    RegisteredBadgeBg = SystemColors.WindowBrush;
                    RegisteredBadgeFg = SystemColors.WindowTextBrush;

                    Success = SystemColors.HighlightBrush;
                    SuccessSoftBg = SystemColors.WindowBrush;
                    SuccessBorder = SystemColors.WindowTextBrush;
                    SuccessBadgeBg = SystemColors.WindowBrush;
                    SuccessBadgeFg = SystemColors.WindowTextBrush;

                    Warning = SystemColors.WindowTextBrush;
                    WarningSoftBg = SystemColors.WindowBrush;
                    WarningBorder = SystemColors.WindowTextBrush;

                    Danger = SystemColors.HighlightBrush;
                    DangerHover = SystemColors.HighlightBrush;
                    DangerPressed = SystemColors.HighlightBrush;
                    DangerSoftBg = SystemColors.WindowBrush;
                    DangerBorder = SystemColors.WindowTextBrush;
                    DangerText = SystemColors.HighlightTextBrush;

                    NeutralBadgeBg = SystemColors.WindowBrush;
                    NeutralBadgeFg = SystemColors.WindowTextBrush;

                    SecondaryBtnBg = SystemColors.ControlBrush;
                    SecondaryBtnHoverBg = SystemColors.HighlightBrush;
                    SecondaryBtnPressedBg = SystemColors.HighlightBrush;
                    SecondaryBtnBorder = SystemColors.WindowTextBrush;
                    SecondaryBtnHoverBorder = SystemColors.HighlightBrush;

                    DisabledBtnBg = SystemColors.ControlBrush;
                    DisabledBtnFg = SystemColors.GrayTextBrush;
                    DisabledBtnBorder = SystemColors.GrayTextBrush;
                    CheckboxBorder = SystemColors.WindowTextBrush;
                    ProgressTrack = SystemColors.ControlBrush;
                    CodeBg = SystemColors.WindowBrush;
                }
                else
                {
                    WindowBg = Freeze(0xF6, 0xF8, 0xFA);
                    HeaderBg = Freeze(0xFF, 0xFF, 0xFF);
                    FooterBg = Freeze(0xFF, 0xFF, 0xFF);
                    CardBg = Freeze(0xFF, 0xFF, 0xFF);
                    CardHoverBg = Freeze(0xF8, 0xFA, 0xFC);
                    CardBorder = Freeze(0xE2, 0xE8, 0xF0);
                    CardHoverBorder = Freeze(0x94, 0xA3, 0xB8);
                    Divider = Freeze(0xE2, 0xE8, 0xF0);
                    SurfaceMuted = Freeze(0xF1, 0xF5, 0xF9);

                    TextPrimary = Freeze(0x0F, 0x17, 0x2A);
                    TextSecondary = Freeze(0x47, 0x55, 0x69);
                    TextMuted = Freeze(0x52, 0x60, 0x71);

                    Accent = Freeze(0x0F, 0x76, 0x6E);
                    AccentHover = Freeze(0x11, 0x5E, 0x59);
                    AccentPressed = Freeze(0x13, 0x4E, 0x4A);
                    AccentSoftBg = Freeze(0xF0, 0xFD, 0xFA);
                    AccentText = Freeze(0xFF, 0xFF, 0xFF);
                    FocusRing = Freeze(0x0D, 0x94, 0x88);

                    RegisteredCardBg = Freeze(0xF8, 0xFD, 0xFC);
                    RegisteredCardBorder = Freeze(0x99, 0xF6, 0xE4);
                    RegisteredCheckBg = Freeze(0x0F, 0x76, 0x6E);
                    RegisteredBadgeBg = Freeze(0xCC, 0xFB, 0xF1);
                    RegisteredBadgeFg = Freeze(0x11, 0x5E, 0x59);

                    Success = Freeze(0x15, 0x80, 0x3D);
                    SuccessSoftBg = Freeze(0xF0, 0xFD, 0xF4);
                    SuccessBorder = Freeze(0xBB, 0xF7, 0xD0);
                    SuccessBadgeBg = Freeze(0xDC, 0xFC, 0xE7);
                    SuccessBadgeFg = Freeze(0x16, 0x65, 0x34);

                    Warning = Freeze(0xB4, 0x53, 0x09);
                    WarningSoftBg = Freeze(0xFF, 0xFB, 0xEB);
                    WarningBorder = Freeze(0xFD, 0xE6, 0x8A);

                    Danger = Freeze(0xB9, 0x1C, 0x1C);
                    DangerHover = Freeze(0x99, 0x1B, 0x1B);
                    DangerPressed = Freeze(0x7F, 0x1D, 0x1D);
                    DangerSoftBg = Freeze(0xFE, 0xF2, 0xF2);
                    DangerBorder = Freeze(0xFE, 0xCA, 0xCA);
                    DangerText = Freeze(0xFF, 0xFF, 0xFF);

                    NeutralBadgeBg = Freeze(0xF1, 0xF5, 0xF9);
                    NeutralBadgeFg = Freeze(0x47, 0x55, 0x69);

                    SecondaryBtnBg = Freeze(0xFF, 0xFF, 0xFF);
                    SecondaryBtnHoverBg = Freeze(0xF1, 0xF5, 0xF9);
                    SecondaryBtnPressedBg = Freeze(0xE2, 0xE8, 0xF0);
                    SecondaryBtnBorder = Freeze(0xCB, 0xD5, 0xE1);
                    SecondaryBtnHoverBorder = Freeze(0x94, 0xA3, 0xB8);

                    DisabledBtnBg = Freeze(0xF1, 0xF5, 0xF9);
                    DisabledBtnFg = Freeze(0x94, 0xA3, 0xB8);
                    DisabledBtnBorder = Freeze(0xE2, 0xE8, 0xF0);
                    CheckboxBorder = Freeze(0x94, 0xA3, 0xB8);
                    ProgressTrack = Freeze(0xE2, 0xE8, 0xF0);
                    CodeBg = Freeze(0xF8, 0xFA, 0xFC);
                }
            }

            private static SolidColorBrush Freeze(byte r, byte g, byte b)
            {
                var brush = new SolidColorBrush(Color.FromRgb(r, g, b));
                brush.Freeze();
                return brush;
            }
        }

        private static readonly HostMeta[] SupportedHosts = new HostMeta[]
        {
            new HostMeta(
                "rex",
                "Rex",
                "Add commands and shortcuts to Rex and reload its configuration.",
                "Open or reload Rex, activate Namedrop from the command palette in a session, and name your panes (for example @reviewer)."),
            new HostMeta(
                "desktop",
                "Herdr Desktop",
                "Add Namedrop to the command palette in local spaces.",
                "Open or restart Herdr Desktop, run \"Namedrop: Activate\" from the command palette in a local space, then run \"Namedrop: Name this pane\"."),
            new HostMeta(
                "tui",
                "Herdr TUI",
                "Link the plugin to your running Herdr terminal server.",
                "Open Herdr TUI, select \"Activate Namedrop\" in your workspace, and name your agent panes.")
        };

        private static readonly AgentMeta[] SupportedAgents = new AgentMeta[]
        {
            new AgentMeta("claude", "Claude Code"),
            new AgentMeta("codex", "Codex")
        };

        private static readonly FontFamily UiFont = new FontFamily("Segoe UI Variable Text, Segoe UI, Arial");
        private static readonly FontFamily MonoFont = new FontFamily("Cascadia Mono, Consolas, Courier New");

        private readonly string _initialAction;
        private readonly Palette _palette;

        private readonly Style _focusVisualStyle;
        private readonly Style _primaryButtonStyle;
        private readonly Style _secondaryButtonStyle;
        private readonly Style _dangerButtonStyle;
        private readonly Style _hostCheckBoxStyle;
        private readonly Style _maintenanceRadioStyle;
        private readonly Style _maintenanceDangerRadioStyle;

        private readonly TextBlock _headerVersionText;
        private readonly Border _headerVersionBadge;
        private readonly StackPanel _stepIndicatorPanel;
        private readonly ScrollViewer _contentScroll;
        private readonly ContentControl _pageHost;
        private readonly TextBlock _footerStatusText;
        private readonly StackPanel _footerButtonsPanel;

        private bool _hasInitialized;
        private bool _isBusy;
        private WizardPage _currentPage;
        private DetectInfo _detect;

        private string _activeAction;
        private string _selectedMaintenanceAction;
        private readonly HashSet<string> _selectedNewHosts;
        private List<string> _lastSubmittedNewHosts;
        private string _lastStdout;
        private string _lastErrorMessage;

        private RadioButton[] _maintenanceRadios;
        private TextBlock _configureSummaryText;

        public Wizard(string initialAction)
        {
            _initialAction = NormalizeAction(initialAction);
            _activeAction = _initialAction;
            _selectedMaintenanceAction = "update";
            _selectedNewHosts = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            _lastSubmittedNewHosts = new List<string>();
            _lastStdout = string.Empty;
            _lastErrorMessage = string.Empty;
            _detect = new DetectInfo();

            _palette = new Palette(SystemParameters.HighContrast);
            _focusVisualStyle = BuildFocusVisualStyle();
            _primaryButtonStyle = BuildButtonStyle(
                _palette.Accent,
                _palette.AccentText,
                _palette.Accent,
                _palette.AccentHover,
                _palette.AccentHover,
                _palette.AccentPressed,
                _palette.DisabledBtnBg,
                _palette.DisabledBtnFg,
                _palette.DisabledBtnBorder,
                104,
                new Thickness(18, 8, 18, 8));
            _secondaryButtonStyle = BuildButtonStyle(
                _palette.SecondaryBtnBg,
                _palette.TextPrimary,
                _palette.SecondaryBtnBorder,
                _palette.SecondaryBtnHoverBg,
                _palette.SecondaryBtnHoverBorder,
                _palette.SecondaryBtnPressedBg,
                _palette.DisabledBtnBg,
                _palette.DisabledBtnFg,
                _palette.DisabledBtnBorder,
                88,
                new Thickness(16, 8, 16, 8));
            _dangerButtonStyle = BuildButtonStyle(
                _palette.Danger,
                _palette.DangerText,
                _palette.Danger,
                _palette.DangerHover,
                _palette.DangerHover,
                _palette.DangerPressed,
                _palette.DisabledBtnBg,
                _palette.DisabledBtnFg,
                _palette.DisabledBtnBorder,
                116,
                new Thickness(18, 8, 18, 8));
            _hostCheckBoxStyle = BuildHostCheckBoxStyle();
            _maintenanceRadioStyle = BuildMaintenanceRadioStyle(false);
            _maintenanceDangerRadioStyle = BuildMaintenanceRadioStyle(true);

            Title = "Namedrop Setup";
            FontFamily = UiFont;
            FontSize = 13.5;
            Background = _palette.WindowBg;
            Foreground = _palette.TextPrimary;
            ResizeMode = ResizeMode.CanResize;
            WindowStartupLocation = WindowStartupLocation.CenterScreen;
            UseLayoutRounding = true;
            SnapsToDevicePixels = true;
            TextOptions.SetTextFormattingMode(this, TextFormattingMode.Ideal);
            TextOptions.SetTextRenderingMode(this, TextRenderingMode.ClearType);

            Rect workArea = SystemParameters.WorkArea;
            double maxW = workArea.Width > 540 ? workArea.Width - 40 : workArea.Width;
            double maxH = workArea.Height > 480 ? workArea.Height - 40 : workArea.Height;
            MinWidth = Math.Min(520, maxW);
            MinHeight = Math.Min(460, maxH);
            Width = Math.Min(730, maxW);
            Height = Math.Min(790, maxH);

            var rootGrid = new Grid { Background = _palette.WindowBg };
            rootGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            rootGrid.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
            rootGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

            // Header
            _headerVersionText = new TextBlock
            {
                FontSize = 11.5,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.RegisteredBadgeFg
            };
            _headerVersionBadge = new Border
            {
                Background = _palette.RegisteredBadgeBg,
                BorderBrush = _palette.HighContrast ? _palette.CardBorder : Brushes.Transparent,
                BorderThickness = new Thickness(_palette.HighContrast ? 1 : 0),
                CornerRadius = new CornerRadius(10),
                Padding = new Thickness(9, 3, 9, 3),
                Margin = new Thickness(0, 0, 6, 0),
                Visibility = Visibility.Collapsed,
                Child = _headerVersionText
            };

            _stepIndicatorPanel = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Margin = new Thickness(0, 10, 0, 0)
            };

            Border headerBorder = BuildHeader();
            Grid.SetRow(headerBorder, 0);
            rootGrid.Children.Add(headerBorder);

            // Scrollable Content
            _pageHost = new ContentControl
            {
                Focusable = false,
                Margin = new Thickness(24, 20, 24, 20)
            };

            _contentScroll = new ScrollViewer
            {
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
                HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
                Focusable = false,
                CanContentScroll = false,
                Content = _pageHost
            };
            Grid.SetRow(_contentScroll, 1);
            rootGrid.Children.Add(_contentScroll);

            // Footer
            _footerStatusText = new TextBlock
            {
                FontSize = 12,
                Foreground = _palette.TextMuted,
                VerticalAlignment = VerticalAlignment.Center,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 0, 12, 0)
            };
            AutomationProperties.SetLiveSetting(_footerStatusText, AutomationLiveSetting.Polite);

            _footerButtonsPanel = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Center
            };

            Border footerBorder = BuildFooter();
            Grid.SetRow(footerBorder, 2);
            rootGrid.Children.Add(footerBorder);

            Content = rootGrid;

            Loaded += OnWindowLoaded;
            PreviewKeyDown += OnWindowPreviewKeyDown;

            ShowDetectingPage();
        }

        private static string NormalizeAction(string action)
        {
            if (string.IsNullOrWhiteSpace(action))
            {
                return "install";
            }
            string lower = action.Trim().ToLowerInvariant();
            if (lower == "install" || lower == "repair" || lower == "uninstall" || lower == "update")
            {
                return lower;
            }
            return "install";
        }

        private Border BuildHeader()
        {
            var outer = new Border
            {
                Background = _palette.HeaderBg,
                BorderBrush = _palette.Divider,
                BorderThickness = new Thickness(0, 0, 0, 1),
                Padding = new Thickness(24, 16, 24, 12)
            };

            var stack = new StackPanel();

            var topGrid = new Grid();
            topGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            topGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            topGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            Border brandMark = BuildBrandBadge();
            brandMark.Margin = new Thickness(0, 0, 12, 0);
            brandMark.VerticalAlignment = VerticalAlignment.Center;
            Grid.SetColumn(brandMark, 0);
            topGrid.Children.Add(brandMark);

            var titleStack = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
            titleStack.Children.Add(new TextBlock
            {
                Text = "Namedrop Setup",
                FontSize = 17,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary
            });
            titleStack.Children.Add(new TextBlock
            {
                Text = "@mentions for Codex, Claude Code, and your terminal",
                FontSize = 12,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 1, 0, 0)
            });
            Grid.SetColumn(titleStack, 1);
            topGrid.Children.Add(titleStack);

            var badgesWrap = new WrapPanel
            {
                VerticalAlignment = VerticalAlignment.Center,
                HorizontalAlignment = HorizontalAlignment.Right,
                Margin = new Thickness(12, 0, 0, 0)
            };
            badgesWrap.Children.Add(_headerVersionBadge);
            badgesWrap.Children.Add(BuildPill("Per-user \u00B7 No admin", _palette.NeutralBadgeBg, _palette.NeutralBadgeFg));
            Grid.SetColumn(badgesWrap, 2);
            topGrid.Children.Add(badgesWrap);

            stack.Children.Add(topGrid);
            stack.Children.Add(_stepIndicatorPanel);
            outer.Child = stack;
            return outer;
        }

        private Border BuildFooter()
        {
            var outer = new Border
            {
                Background = _palette.FooterBg,
                BorderBrush = _palette.Divider,
                BorderThickness = new Thickness(0, 1, 0, 0),
                Padding = new Thickness(24, 14, 24, 14)
            };

            var grid = new Grid();
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            Grid.SetColumn(_footerStatusText, 0);
            grid.Children.Add(_footerStatusText);

            Grid.SetColumn(_footerButtonsPanel, 1);
            grid.Children.Add(_footerButtonsPanel);

            outer.Child = grid;
            return outer;
        }

        private Border BuildBrandBadge()
        {
            Brush badgeBg;
            if (_palette.HighContrast)
            {
                badgeBg = _palette.Accent;
            }
            else
            {
                var grad = new LinearGradientBrush(
                    Color.FromRgb(0x0D, 0x94, 0x88),
                    Color.FromRgb(0x0F, 0x76, 0x6E),
                    new Point(0, 0),
                    new Point(1, 1));
                grad.Freeze();
                badgeBg = grad;
            }

            var canvas = new Canvas
            {
                Width = 22,
                Height = 22
            };

            // Geometric "@" mention mark
            var ring = new Path
            {
                Data = Geometry.Parse("M 14.5,11 C 14.5,13 13,14.5 11,14.5 C 9,14.5 7.5,13 7.5,11 C 7.5,9 9,7.5 11,7.5 C 13,7.5 14.5,9 14.5,11 Z M 14.5,8 L 14.5,12.5 C 14.5,14 15.5,14.8 16.8,14.5 C 18.2,14.2 19,12.7 19,11 C 19,6.6 15.4,3 11,3 C 6.6,3 3,6.6 3,11 C 3,15.4 6.6,19 11,19 C 13.2,19 15.1,18.2 16.5,16.8"),
                Stroke = _palette.AccentText,
                StrokeThickness = 1.9,
                StrokeStartLineCap = PenLineCap.Round,
                StrokeEndLineCap = PenLineCap.Round,
                StrokeLineJoin = PenLineJoin.Round
            };
            canvas.Children.Add(ring);

            var badge = new Border
            {
                Width = 38,
                Height = 38,
                CornerRadius = new CornerRadius(9),
                Background = badgeBg,
                Child = new Viewbox
                {
                    Width = 22,
                    Height = 22,
                    Stretch = Stretch.Uniform,
                    Child = canvas
                }
            };
            return badge;
        }

        private void UpdateStepIndicator(int activeStep)
        {
            // activeStep: 0 = Check, 1 = Options, 2 = Applying, 3 = Done
            _stepIndicatorPanel.Children.Clear();
            string[] labels = new string[]
            {
                "1. Options",
                "2. Apply",
                "3. Done"
            };

            for (int i = 0; i < labels.Length; i++)
            {
                int stepNum = i + 1;
                bool isCurrent = (activeStep == stepNum);
                bool isDone = (activeStep > stepNum);

                if (i > 0)
                {
                    _stepIndicatorPanel.Children.Add(new TextBlock
                    {
                        Text = "\u203A",
                        FontSize = 13,
                        Foreground = _palette.TextMuted,
                        Margin = new Thickness(8, 0, 8, 0),
                        VerticalAlignment = VerticalAlignment.Center
                    });
                }

                var item = new StackPanel
                {
                    Orientation = Orientation.Horizontal,
                    VerticalAlignment = VerticalAlignment.Center
                };

                var dot = new Ellipse
                {
                    Width = 7,
                    Height = 7,
                    Margin = new Thickness(0, 1, 6, 0),
                    VerticalAlignment = VerticalAlignment.Center,
                    Fill = isCurrent || isDone ? _palette.Accent : _palette.CardBorder
                };
                item.Children.Add(dot);

                var lbl = new TextBlock
                {
                    Text = labels[i],
                    FontSize = 12,
                    FontWeight = isCurrent ? FontWeights.SemiBold : FontWeights.Normal,
                    Foreground = isCurrent ? _palette.TextPrimary : (isDone ? _palette.Accent : _palette.TextMuted)
                };
                item.Children.Add(lbl);
                _stepIndicatorPanel.Children.Add(item);
            }
        }

        private void UpdateHeaderVersion()
        {
            string formatted = FormatVersion(_detect.Version);
            if (formatted.Length > 0)
            {
                _headerVersionText.Text = formatted;
                _headerVersionBadge.Visibility = Visibility.Visible;
            }
            else
            {
                _headerVersionBadge.Visibility = Visibility.Collapsed;
            }
        }

        private async void OnWindowLoaded(object sender, RoutedEventArgs e)
        {
            if (_hasInitialized)
            {
                return;
            }
            _hasInitialized = true;
            await RunDetectAsync();
        }

        protected override void OnClosing(CancelEventArgs e)
        {
            if (_isBusy)
            {
                e.Cancel = true;
                _footerStatusText.Text = "Setup is busy — please wait for the current operation to finish before closing.";
                _footerStatusText.Foreground = _palette.Warning;
                return;
            }
            base.OnClosing(e);
        }

        private void OnWindowPreviewKeyDown(object sender, KeyEventArgs e)
        {
            if (_isBusy && e.Key == Key.Escape)
            {
                e.Handled = true;
                _footerStatusText.Text = "Setup is busy — please wait for the current operation to finish.";
                _footerStatusText.Foreground = _palette.Warning;
                return;
            }

            if (_currentPage == WizardPage.Maintenance && _maintenanceRadios != null && _maintenanceRadios.Length > 0)
            {
                if (e.Key == Key.Down || e.Key == Key.Up)
                {
                    int focusedIndex = -1;
                    for (int i = 0; i < _maintenanceRadios.Length; i++)
                    {
                        if (_maintenanceRadios[i].IsKeyboardFocused)
                        {
                            focusedIndex = i;
                            break;
                        }
                    }

                    if (focusedIndex >= 0)
                    {
                        int delta = (e.Key == Key.Down) ? 1 : -1;
                        int next = (focusedIndex + delta + _maintenanceRadios.Length) % _maintenanceRadios.Length;
                        _maintenanceRadios[next].IsChecked = true;
                        _maintenanceRadios[next].Focus();
                        e.Handled = true;
                    }
                }
            }
        }

        private async Task RunDetectAsync()
        {
            if (_isBusy)
            {
                return;
            }
            _isBusy = true;
            ShowDetectingPage();

            string stdout = null;
            Exception error = null;
            try
            {
                stdout = await Task.Run(() => Engine.Run("detect", string.Empty));
                _detect = DetectInfo.Parse(stdout);
            }
            catch (Exception ex)
            {
                error = ex;
            }

            _isBusy = false;

            if (error != null)
            {
                _lastErrorMessage = ExtractExceptionMessage(error);
                ShowDetectErrorPage();
                return;
            }

            UpdateHeaderVersion();
            _selectedNewHosts.Clear();
            RouteAfterDetect();
        }

        private void RouteAfterDetect()
        {
            if (_initialAction == "install")
            {
                if (_detect.Installed)
                {
                    _selectedMaintenanceAction = "update";
                    ShowMaintenancePage();
                }
                else
                {
                    _activeAction = "install";
                    ShowConfigurePage();
                }
                return;
            }

            if (!_detect.Installed)
            {
                ShowNotInstalledNoticePage();
                return;
            }

            _activeAction = _initialAction;
            if (_activeAction == "uninstall")
            {
                ShowUninstallConfirmPage();
            }
            else
            {
                ShowConfigurePage();
            }
        }

        private async Task RunActionAsync(string action, List<string> newHostIds)
        {
            if (_isBusy)
            {
                return;
            }
            _activeAction = action;
            _lastSubmittedNewHosts = new List<string>(newHostIds);
            string hostsArg = (action == "uninstall") ? string.Empty : JoinHostIds(newHostIds);

            _isBusy = true;
            ShowProgressPage(action, newHostIds);

            string stdout = null;
            Exception error = null;
            try
            {
                stdout = await Task.Run(() => Engine.Run(action, hostsArg));
            }
            catch (Exception ex)
            {
                error = ex;
            }

            _isBusy = false;

            if (error != null)
            {
                _lastErrorMessage = ExtractExceptionMessage(error);
                ShowFailurePage();
                return;
            }

            _lastStdout = stdout ?? string.Empty;
            ShowSuccessPage();
        }

        // ------------------------------------------------------------------
        // Pages
        // ------------------------------------------------------------------

        private void ShowDetectingPage()
        {
            _currentPage = WizardPage.Detecting;
            UpdateStepIndicator(0);

            var panel = new StackPanel
            {
                VerticalAlignment = VerticalAlignment.Center,
                Margin = new Thickness(0, 32, 0, 32)
            };

            var card = CreateCard(new Thickness(24, 24, 24, 24));
            var inner = new StackPanel();
            inner.Children.Add(new TextBlock
            {
                Text = "Checking your system\u2026",
                FontSize = 18,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary
            });
            inner.Children.Add(new TextBlock
            {
                Text = "Looking for an existing Namedrop installation, terminal hosts (Rex, Herdr Desktop, Herdr TUI), and agent tools (Claude Code, Codex).",
                FontSize = 13,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 6, 0, 18)
            });

            var bar = new ProgressBar
            {
                IsIndeterminate = true,
                Height = 6,
                Foreground = _palette.Accent,
                Background = _palette.ProgressTrack,
                BorderThickness = new Thickness(0)
            };
            AutomationProperties.SetName(bar, "Detecting existing Namedrop installation and terminal hosts");
            inner.Children.Add(bar);

            card.Child = inner;
            panel.Children.Add(card);

            SetPageContent(panel, null);
            SetFooter("Inspecting per-user environment\u2026", new Button[] { CreateDisabledCloseButton() });
        }

        private void ShowDetectErrorPage()
        {
            _currentPage = WizardPage.DetectError;
            UpdateStepIndicator(0);

            var panel = new StackPanel();

            panel.Children.Add(BuildBanner(
                "Could not inspect this system",
                "Setup could not check your current Namedrop installation state. Review the error below and retry.",
                _palette.DangerSoftBg,
                _palette.DangerBorder,
                BuildCircleIcon(_palette.Danger, _palette.DangerText, "M 6,6 L 14,14 M 14,6 L 6,14")));

            panel.Children.Add(BuildErrorDetailsCard(_lastErrorMessage));

            var tipsCard = CreateCard(new Thickness(16, 14, 16, 14));
            tipsCard.Margin = new Thickness(0, 12, 0, 0);
            var tips = new StackPanel();
            tips.Children.Add(CreateSectionTitle("What you can try"));
            tips.Children.Add(BuildBullet("Close any running Namedrop setup instance and click Retry."));
            tips.Children.Add(BuildBullet("Verify that your user profile and local app data folder are accessible."));
            tips.Children.Add(BuildBullet("Copy the error details if you need to report the issue."));
            tipsCard.Child = tips;
            panel.Children.Add(tipsCard);

            var closeBtn = CreateButton("_Close", _secondaryButtonStyle, false, true, (s, e) => Close());
            var retryBtn = CreateButton("_Retry", _primaryButtonStyle, true, false, async (s, e) => { await RunDetectAsync(); });

            SetPageContent(panel, retryBtn);
            SetFooter("Detection failed.", new Button[] { closeBtn, retryBtn });
        }

        private void ShowMaintenancePage()
        {
            _currentPage = WizardPage.Maintenance;
            UpdateStepIndicator(1);

            var panel = new StackPanel();

            panel.Children.Add(new TextBlock
            {
                Text = "Manage your Namedrop installation",
                FontSize = 19,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap
            });
            panel.Children.Add(new TextBlock
            {
                Text = "Namedrop is already installed for your account. Choose what you would like to do.",
                FontSize = 13.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 4, 0, 14)
            });

            // Existing install summary card
            var summaryCard = CreateCard(new Thickness(14, 12, 14, 12));
            summaryCard.Margin = new Thickness(0, 0, 0, 16);
            var summaryGrid = new Grid();
            summaryGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            summaryGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            summaryGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            summaryGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            summaryGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

            AddKeyValueRow(summaryGrid, 0, "Install folder", string.IsNullOrEmpty(_detect.Dest) ? "(Per-user location)" : _detect.Dest, true);
            string verLabel = FormatVersion(_detect.Version);
            AddKeyValueRow(summaryGrid, 1, "Bundled package", verLabel.Length > 0 ? "Namedrop " + verLabel : "Current setup package", false);
            AddKeyValueRow(summaryGrid, 2, "Registered hosts", FormatHostList(_detect.Registered, "None registered yet"), false);
            summaryCard.Child = summaryGrid;
            panel.Children.Add(summaryCard);

            // Action choices
            string updateDesc = verLabel.Length > 0
                ? string.Format("Apply bundled {0} to your existing installation. Keeps your state and existing host registrations, and lets you add new hosts. Future updates work by rerunning the latest Setup.", verLabel)
                : "Apply this Setup package's newer version to your existing installation. Keeps your state and existing host registrations, and lets you add new hosts.";

            var rbUpdate = CreateMaintenanceRadio(
                "update",
                "Update Namedrop",
                "Recommended when running a newer Setup package",
                updateDesc,
                false);
            var rbRepair = CreateMaintenanceRadio(
                "repair",
                "Repair or add terminal hosts",
                null,
                "Reinstall Namedrop files in place and optionally register additional terminal hosts (Rex, Herdr Desktop, Herdr TUI) while keeping existing integrations.",
                false);
            var rbUninstall = CreateMaintenanceRadio(
                "uninstall",
                "Uninstall Namedrop",
                "Keeps saved state",
                "Remove Namedrop program files and automatically unregister installed host integrations. Your names, groups, and message history stay intact.",
                true);

            _maintenanceRadios = new RadioButton[] { rbUpdate, rbRepair, rbUninstall };
            panel.Children.Add(rbUpdate);
            panel.Children.Add(rbRepair);
            panel.Children.Add(rbUninstall);

            RadioButton focusTarget = rbUpdate;
            if (_selectedMaintenanceAction == "repair")
            {
                rbRepair.IsChecked = true;
                focusTarget = rbRepair;
            }
            else if (_selectedMaintenanceAction == "uninstall")
            {
                rbUninstall.IsChecked = true;
                focusTarget = rbUninstall;
            }
            else
            {
                rbUpdate.IsChecked = true;
                _selectedMaintenanceAction = "update";
            }

            var cancelBtn = CreateButton("_Cancel", _secondaryButtonStyle, false, true, (s, e) => Close());
            var continueBtn = CreateButton("_Continue", _primaryButtonStyle, true, false, (s, e) =>
            {
                _activeAction = _selectedMaintenanceAction;
                if (_activeAction == "uninstall")
                {
                    ShowUninstallConfirmPage();
                }
                else
                {
                    ShowConfigurePage();
                }
            });

            SetPageContent(panel, focusTarget);
            SetFooter("Use Up/Down arrows or click to select an option.", new Button[] { cancelBtn, continueBtn });
        }

        private RadioButton CreateMaintenanceRadio(string actionId, string title, string badgeText, string description, bool isDanger)
        {
            var contentStack = new StackPanel();
            var headerRow = new WrapPanel { VerticalAlignment = VerticalAlignment.Center };
            headerRow.Children.Add(new TextBlock
            {
                Text = title,
                FontSize = 14,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                Margin = new Thickness(0, 0, 8, 0)
            });
            if (!string.IsNullOrEmpty(badgeText))
            {
                headerRow.Children.Add(BuildPill(
                    badgeText,
                    isDanger ? _palette.SuccessBadgeBg : _palette.RegisteredBadgeBg,
                    isDanger ? _palette.SuccessBadgeFg : _palette.RegisteredBadgeFg));
            }
            contentStack.Children.Add(headerRow);
            contentStack.Children.Add(new TextBlock
            {
                Text = description,
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 4, 0, 0)
            });

            var rb = new RadioButton
            {
                GroupName = "MaintenanceAction",
                Style = isDanger ? _maintenanceDangerRadioStyle : _maintenanceRadioStyle,
                Content = contentStack
            };
            AutomationProperties.SetName(rb, title);
            AutomationProperties.SetHelpText(rb, description);
            rb.Checked += (s, e) => { _selectedMaintenanceAction = actionId; };
            return rb;
        }

        private void ShowNotInstalledNoticePage()
        {
            _currentPage = WizardPage.NotInstalledNotice;
            UpdateStepIndicator(1);

            string actionLabel = CapitalizeAction(_initialAction);
            var panel = new StackPanel();

            panel.Children.Add(BuildBanner(
                "Namedrop is not currently installed",
                string.Format("Setup was opened to {0}, but no existing Namedrop installation was found for your Windows account.", _initialAction),
                _palette.WarningSoftBg,
                _palette.WarningBorder,
                BuildCircleIcon(_palette.Warning, _palette.AccentText, "M 10,6 L 10,11.2 M 10,14 L 10,14.4")));

            var card = CreateCard(new Thickness(16, 14, 16, 14));
            card.Margin = new Thickness(0, 14, 0, 0);
            var inner = new StackPanel();
            inner.Children.Add(CreateSectionTitle("Install Namedrop instead?"));
            string destText = string.IsNullOrEmpty(_detect.Dest) ? "your per-user local app folder" : _detect.Dest;
            inner.Children.Add(new TextBlock
            {
                Text = string.Format("You can install Namedrop cleanly to {0} without administrator privileges, and optionally register Rex, Herdr Desktop, or Herdr TUI.", destText),
                FontSize = 13,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 4, 0, 0)
            });
            card.Child = inner;
            panel.Children.Add(card);

            var closeBtn = CreateButton("_Close", _secondaryButtonStyle, false, true, (s, e) => Close());
            var installBtn = CreateButton("_Install Namedrop", _primaryButtonStyle, true, false, (s, e) =>
            {
                _activeAction = "install";
                ShowConfigurePage();
            });

            SetPageContent(panel, installBtn);
            SetFooter(actionLabel + " skipped — no existing installation detected.", new Button[] { closeBtn, installBtn });
        }

        private void ShowConfigurePage()
        {
            _currentPage = WizardPage.Configure;
            UpdateStepIndicator(1);

            string verLabel = FormatVersion(_detect.Version);
            string heading;
            string subtitle;
            string primaryLabel;

            if (_activeAction == "update")
            {
                heading = verLabel.Length > 0 ? "Update Namedrop to " + verLabel : "Update Namedrop";
                subtitle = "Applies this Setup package's bundled version to your existing installation. To update in the future, download and rerun the latest Setup. Existing host registrations and Namedrop state are preserved.";
                primaryLabel = "_Update Namedrop";
            }
            else if (_activeAction == "repair")
            {
                heading = "Repair Namedrop";
                subtitle = "Reinstalls Namedrop files in place while keeping your settings, state, and existing host registrations. You can also opt in to additional terminal hosts below.";
                primaryLabel = "_Repair Namedrop";
            }
            else
            {
                heading = verLabel.Length > 0 ? "Install Namedrop " + verLabel : "Install Namedrop";
                subtitle = "Choose where you want to use Namedrop. You can add integrations later by running Setup again.";
                primaryLabel = "_Install Namedrop";
            }

            var panel = new StackPanel();

            panel.Children.Add(new TextBlock
            {
                Text = heading,
                FontSize = 19,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap
            });
            panel.Children.Add(new TextBlock
            {
                Text = subtitle,
                FontSize = 13.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 4, 0, 14)
            });

            // Destination card
            var destCard = CreateCard(new Thickness(14, 11, 14, 11));
            destCard.Margin = new Thickness(0, 0, 0, 16);
            var destGrid = new Grid();
            destGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            destGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            destGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            destGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

            AddKeyValueRow(destGrid, 0, "Install location", string.IsNullOrEmpty(_detect.Dest) ? "(Per-user local app directory)" : _detect.Dest, true);
            destCard.Child = destGrid;
            panel.Children.Add(destCard);

            // Terminal Host Opt-in Section
            panel.Children.Add(CreateSectionTitle("Connect your apps (optional)"));

            bool hasAnyExistingHost = HasAnyRegisteredHost();
            string hostIntro = hasAnyExistingHost
                ? "Existing connections stay in place. New connections can change Claude Code permissions, Codex rules and plugin settings."
                : "Connecting an app can change Claude Code permissions, Codex rules and plugin settings. Leave all boxes clear to install only Namedrop.";

            panel.Children.Add(new TextBlock
            {
                Text = hostIntro,
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 2, 0, 10)
            });

            Control firstFocusControl = null;

            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                HostMeta host = SupportedHosts[i];
                bool isRegistered = _detect.IsRegistered(host.Id);
                bool isDetected = _detect.IsHostDetected(host.Id);

                CheckBox cb = CreateHostCardCheckBox(host, isRegistered, isDetected);
                if (firstFocusControl == null && !isRegistered)
                {
                    firstFocusControl = cb;
                }
                panel.Children.Add(cb);
            }

            // Agent hooks section (NO checkboxes!)
            panel.Children.Add(BuildAgentHooksCard());

            // Live summary strip
            var summaryBanner = new Border
            {
                Background = _palette.SurfaceMuted,
                BorderBrush = _palette.CardBorder,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(8),
                Padding = new Thickness(14, 10, 14, 10),
                Margin = new Thickness(0, 14, 0, 0)
            };
            _configureSummaryText = new TextBlock
            {
                FontSize = 12.5,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap
            };
            AutomationProperties.SetLiveSetting(_configureSummaryText, AutomationLiveSetting.Polite);
            summaryBanner.Child = _configureSummaryText;
            panel.Children.Add(summaryBanner);
            UpdateConfigureSummary();

            // Footer buttons
            var buttons = new List<Button>();
            if (_detect.Installed)
            {
                buttons.Add(CreateButton("_Back", _secondaryButtonStyle, false, false, (s, e) => ShowMaintenancePage()));
            }
            buttons.Add(CreateButton("_Cancel", _secondaryButtonStyle, false, true, (s, e) => Close()));
            var primaryBtn = CreateButton(primaryLabel, _primaryButtonStyle, true, false, async (s, e) =>
            {
                List<string> newHosts = GetOrderedSelectedNewHosts();
                await RunActionAsync(_activeAction, newHosts);
            });
            buttons.Add(primaryBtn);

            SetPageContent(panel, firstFocusControl ?? primaryBtn);
            SetFooter("Per-user setup \u00B7 No admin rights required.", buttons.ToArray());
        }

        private CheckBox CreateHostCardCheckBox(HostMeta host, bool isRegistered, bool isDetected)
        {
            var stack = new StackPanel();
            var topRow = new WrapPanel { VerticalAlignment = VerticalAlignment.Center };

            topRow.Children.Add(new TextBlock
            {
                Text = host.Name,
                FontSize = 14,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                Margin = new Thickness(0, 0, 8, 0),
                VerticalAlignment = VerticalAlignment.Center
            });

            if (isRegistered)
            {
                topRow.Children.Add(BuildPill("Already registered \u00B7 Preserved", _palette.RegisteredBadgeBg, _palette.RegisteredBadgeFg));
            }
            if (isDetected)
            {
                Border detectedPill = BuildPill("Detected", _palette.SuccessBadgeBg, _palette.SuccessBadgeFg);
                if (isRegistered)
                {
                    detectedPill.Margin = new Thickness(6, 0, 0, 0);
                }
                topRow.Children.Add(detectedPill);
            }
            else if (!isRegistered)
            {
                topRow.Children.Add(BuildPill("Not detected", _palette.NeutralBadgeBg, _palette.NeutralBadgeFg));
            }

            stack.Children.Add(topRow);

            stack.Children.Add(new TextBlock
            {
                Text = host.Description,
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 3, 0, 0)
            });

            TextBlock notDetectedHint = null;
            if (!isRegistered && !isDetected)
            {
                notDetectedHint = new TextBlock
                {
                    Text = "This host was not detected automatically. Setup will still attempt registration if it is installed in a custom location.",
                    FontSize = 11.5,
                    Foreground = _palette.Warning,
                    TextWrapping = TextWrapping.Wrap,
                    Margin = new Thickness(0, 5, 0, 0),
                    Visibility = _selectedNewHosts.Contains(host.Id) ? Visibility.Visible : Visibility.Collapsed
                };
                stack.Children.Add(notDetectedHint);
            }

            var cb = new CheckBox
            {
                Style = _hostCheckBoxStyle,
                Content = stack
            };

            if (isRegistered)
            {
                cb.IsChecked = true;
                cb.IsEnabled = false;
                cb.Cursor = Cursors.Arrow;
                AutomationProperties.SetName(cb, host.Name + " (already registered, preserved)");
                AutomationProperties.SetHelpText(cb, host.Description + " Already registered and will be preserved.");
            }
            else
            {
                cb.IsChecked = _selectedNewHosts.Contains(host.Id);
                string statusText = isDetected ? "Detected on this PC" : "Not detected automatically";
                AutomationProperties.SetName(cb, "Register " + host.Name + " (" + statusText + ")");
                AutomationProperties.SetHelpText(cb, host.Description);

                string hostId = host.Id;
                cb.Checked += (s, e) =>
                {
                    _selectedNewHosts.Add(hostId);
                    if (notDetectedHint != null)
                    {
                        notDetectedHint.Visibility = Visibility.Visible;
                    }
                    UpdateConfigureSummary();
                };
                cb.Unchecked += (s, e) =>
                {
                    _selectedNewHosts.Remove(hostId);
                    if (notDetectedHint != null)
                    {
                        notDetectedHint.Visibility = Visibility.Collapsed;
                    }
                    UpdateConfigureSummary();
                };
            }

            return cb;
        }

        private Border BuildAgentHooksCard()
        {
            var card = new Border
            {
                Background = _palette.CardBg,
                BorderBrush = _palette.CardBorder,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(8),
                Padding = new Thickness(14, 12, 14, 12),
                Margin = new Thickness(0, 8, 0, 0)
            };

            var stack = new StackPanel();

            var titleRow = new WrapPanel { VerticalAlignment = VerticalAlignment.Center };
            titleRow.Children.Add(new TextBlock
            {
                Text = "Claude Code and Codex",
                FontSize = 13.5,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                Margin = new Thickness(0, 0, 8, 0)
            });
            titleRow.Children.Add(BuildPill("Bundled via host registration", _palette.RegisteredBadgeBg, _palette.RegisteredBadgeFg));
            stack.Children.Add(titleRow);

            stack.Children.Add(new TextBlock
            {
                Text = "Rex installs agent hooks during registration. In Herdr, activate Namedrop in your workspace to finish setup.",
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 5, 0, 10)
            });

            var statusWrap = new WrapPanel();
            for (int i = 0; i < SupportedAgents.Length; i++)
            {
                AgentMeta agent = SupportedAgents[i];
                bool detected = _detect.IsHostDetected(agent.Id);
                bool registered = _detect.IsRegistered(agent.Id);

                var chip = new Border
                {
                    Background = _palette.SurfaceMuted,
                    BorderBrush = _palette.CardBorder,
                    BorderThickness = new Thickness(1),
                    CornerRadius = new CornerRadius(6),
                    Padding = new Thickness(10, 6, 10, 6),
                    Margin = new Thickness(0, 0, 8, 4)
                };

                var chipRow = new StackPanel
                {
                    Orientation = Orientation.Horizontal,
                    VerticalAlignment = VerticalAlignment.Center
                };

                chipRow.Children.Add(new Ellipse
                {
                    Width = 8,
                    Height = 8,
                    Margin = new Thickness(0, 0, 7, 0),
                    VerticalAlignment = VerticalAlignment.Center,
                    Fill = detected ? _palette.Success : _palette.TextMuted
                });

                chipRow.Children.Add(new TextBlock
                {
                    Text = agent.Name,
                    FontSize = 12.5,
                    FontWeight = FontWeights.SemiBold,
                    Foreground = _palette.TextPrimary,
                    Margin = new Thickness(0, 0, 6, 0),
                    VerticalAlignment = VerticalAlignment.Center
                });

                string statusLabel;
                if (registered && detected)
                {
                    statusLabel = "Detected \u00B7 Hooks installed";
                }
                else if (registered)
                {
                    statusLabel = "Hooks installed";
                }
                else if (detected)
                {
                    statusLabel = "Detected";
                }
                else
                {
                    statusLabel = "Not detected";
                }

                chipRow.Children.Add(new TextBlock
                {
                    Text = statusLabel,
                    FontSize = 12,
                    Foreground = detected || registered ? _palette.SuccessBadgeFg : _palette.TextSecondary,
                    VerticalAlignment = VerticalAlignment.Center
                });

                chip.Child = chipRow;
                AutomationProperties.SetName(chip, agent.Name + ": " + statusLabel);
                statusWrap.Children.Add(chip);
            }
            stack.Children.Add(statusWrap);

            stack.Children.Add(new TextBlock
            {
                Text = "Tip: Start fresh Claude Code or Codex sessions after setup so agents load the updated hooks.",
                FontSize = 11.5,
                Foreground = _palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 6, 0, 0)
            });

            card.Child = stack;
            return card;
        }

        private void UpdateConfigureSummary()
        {
            if (_configureSummaryText == null)
            {
                return;
            }

            List<string> newHosts = GetOrderedSelectedNewHosts();
            List<string> preservedHosts = GetOrderedRegisteredHosts();
            string ver = FormatVersion(_detect.Version);
            string verb;
            if (_activeAction == "update")
            {
                verb = ver.Length > 0 ? "Update to Namedrop " + ver : "Update Namedrop";
            }
            else if (_activeAction == "repair")
            {
                verb = "Repair Namedrop";
            }
            else
            {
                verb = ver.Length > 0 ? "Install Namedrop " + ver : "Install Namedrop";
            }

            var sb = new StringBuilder();
            sb.Append(verb);

            if (newHosts.Count > 0)
            {
                sb.Append(" \u00B7 Register new: ");
                sb.Append(FormatHostIdList(newHosts));
                sb.Append(" (includes Claude Code & Codex hooks)");
            }
            else
            {
                sb.Append(" \u00B7 No new host registrations selected");
            }

            if (preservedHosts.Count > 0)
            {
                sb.Append(" \u00B7 Preserving: ");
                sb.Append(FormatHostIdList(preservedHosts));
            }

            sb.Append(".");
            _configureSummaryText.Text = sb.ToString();
        }

        private void ShowUninstallConfirmPage()
        {
            _currentPage = WizardPage.UninstallConfirm;
            UpdateStepIndicator(1);

            var panel = new StackPanel();

            panel.Children.Add(BuildBanner(
                "Confirm uninstall",
                "This will remove Namedrop program files and automatically unregister installed terminal host integrations for your account.",
                _palette.DangerSoftBg,
                _palette.DangerBorder,
                BuildCircleIcon(_palette.Danger, _palette.DangerText, "M 10,5.5 L 10,11.2 M 10,14 L 10,14.5")));

            // What will be removed
            var removeCard = CreateCard(new Thickness(16, 14, 16, 14));
            removeCard.Margin = new Thickness(0, 14, 0, 0);
            var removeStack = new StackPanel();
            removeStack.Children.Add(CreateSectionTitle("What will be removed"));

            string destDisplay = string.IsNullOrEmpty(_detect.Dest) ? "the Namedrop per-user installation directory" : _detect.Dest;
            removeStack.Children.Add(BuildBullet("Namedrop program files at " + destDisplay + "."));

            List<string> registeredHosts = GetOrderedRegisteredHosts();
            if (registeredHosts.Count > 0)
            {
                removeStack.Children.Add(BuildBullet("Installed host integrations (removed automatically): " + FormatHostIdList(registeredHosts) + ", along with their bundled Claude Code and Codex hooks."));
            }
            else
            {
                removeStack.Children.Add(BuildBullet("Any installed terminal host integrations and bundled agent hooks (removed automatically)."));
            }

            removeCard.Child = removeStack;
            panel.Children.Add(removeCard);

            // What will be kept (State preserved)
            var keepCard = new Border
            {
                Background = _palette.SuccessSoftBg,
                BorderBrush = _palette.SuccessBorder,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(8),
                Padding = new Thickness(16, 14, 16, 14),
                Margin = new Thickness(0, 12, 0, 0)
            };
            var keepStack = new StackPanel();
            var keepHeader = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
            keepHeader.Children.Add(BuildCircleIcon(_palette.Success, _palette.AccentText, "M 5.5,10.2 L 8.5,13.2 L 14.5,7"));
            keepHeader.Children.Add(new TextBlock
            {
                Text = "Your Namedrop state is kept",
                FontSize = 14,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                Margin = new Thickness(10, 0, 0, 0),
                VerticalAlignment = VerticalAlignment.Center
            });
            keepStack.Children.Add(keepHeader);
            keepStack.Children.Add(new TextBlock
            {
                Text = "Saved agent names, groups, personas, and message history remain in your local state directory, so reinstalling Namedrop later brings them back.",
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 6, 0, 0)
            });
            keepCard.Child = keepStack;
            panel.Children.Add(keepCard);

            panel.Children.Add(new TextBlock
            {
                Text = "Before uninstalling, close any active Namedrop popups or Channels servers so files are not locked.",
                FontSize = 12,
                Foreground = _palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(2, 12, 2, 0)
            });

            var buttons = new List<Button>();
            buttons.Add(CreateButton("_Back", _secondaryButtonStyle, false, false, (s, e) => ShowMaintenancePage()));
            var cancelBtn = CreateButton("_Cancel", _secondaryButtonStyle, false, true, (s, e) => Close());
            buttons.Add(cancelBtn);
            // Deliberately not IsDefault so a stray Enter press cannot accidentally uninstall
            var uninstallBtn = CreateButton("_Uninstall Namedrop", _dangerButtonStyle, false, false, async (s, e) =>
            {
                await RunActionAsync("uninstall", new List<string>());
            });
            buttons.Add(uninstallBtn);

            SetPageContent(panel, cancelBtn);
            SetFooter("Review what will be removed and click Uninstall Namedrop to proceed.", buttons.ToArray());
        }

        private void ShowProgressPage(string action, List<string> newHostIds)
        {
            _currentPage = WizardPage.Progress;
            UpdateStepIndicator(2);

            string title;
            string detail;
            bool isUninstall = (action == "uninstall");

            if (action == "update")
            {
                string ver = FormatVersion(_detect.Version);
                title = ver.Length > 0 ? "Updating Namedrop to " + ver + "\u2026" : "Updating Namedrop\u2026";
                detail = newHostIds.Count > 0
                    ? "Replacing program files, preserving existing integrations, and registering " + FormatHostIdList(newHostIds) + "."
                    : "Replacing program files in place while preserving your state and existing integrations.";
            }
            else if (action == "repair")
            {
                title = "Repairing Namedrop\u2026";
                detail = newHostIds.Count > 0
                    ? "Verifying installation files, preserving existing integrations, and registering " + FormatHostIdList(newHostIds) + "."
                    : "Verifying and repairing Namedrop files while preserving existing integrations.";
            }
            else if (isUninstall)
            {
                title = "Uninstalling Namedrop\u2026";
                detail = "Removing installed host integrations and Namedrop program files while keeping your saved state.";
            }
            else
            {
                string ver = FormatVersion(_detect.Version);
                title = ver.Length > 0 ? "Installing Namedrop " + ver + "\u2026" : "Installing Namedrop\u2026";
                detail = newHostIds.Count > 0
                    ? "Copying program files and registering " + FormatHostIdList(newHostIds) + " (with bundled Claude Code and Codex hooks)."
                    : "Copying Namedrop program files to your per-user installation directory.";
            }

            var panel = new StackPanel { Margin = new Thickness(0, 24, 0, 24) };

            var card = CreateCard(new Thickness(24, 24, 24, 24));
            var inner = new StackPanel();
            inner.Children.Add(new TextBlock
            {
                Text = title,
                FontSize = 18,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap
            });
            inner.Children.Add(new TextBlock
            {
                Text = detail,
                FontSize = 13,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 6, 0, 18)
            });

            var bar = new ProgressBar
            {
                IsIndeterminate = true,
                Height = 6,
                Foreground = isUninstall ? _palette.Danger : _palette.Accent,
                Background = _palette.ProgressTrack,
                BorderThickness = new Thickness(0)
            };
            AutomationProperties.SetName(bar, title);
            inner.Children.Add(bar);

            if (!string.IsNullOrEmpty(_detect.Dest))
            {
                inner.Children.Add(new TextBlock
                {
                    Text = "Location: " + _detect.Dest,
                    FontFamily = MonoFont,
                    FontSize = 11.5,
                    Foreground = _palette.TextMuted,
                    TextWrapping = TextWrapping.Wrap,
                    Margin = new Thickness(0, 14, 0, 0)
                });
            }

            inner.Children.Add(new TextBlock
            {
                Text = "Please wait until this step finishes. Closing the window is disabled while changes are in progress.",
                FontSize = 12,
                Foreground = _palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 10, 0, 0)
            });

            card.Child = inner;
            panel.Children.Add(card);

            SetPageContent(panel, null);
            SetFooter("Working\u2026 Please wait.", new Button[] { CreateDisabledCloseButton() });
        }

        private void ShowFailurePage()
        {
            _currentPage = WizardPage.Failure;
            UpdateStepIndicator(2);

            string title;
            if (_activeAction == "update")
            {
                title = "Update did not complete";
            }
            else if (_activeAction == "repair")
            {
                title = "Repair did not complete";
            }
            else if (_activeAction == "uninstall")
            {
                title = "Uninstall did not complete";
            }
            else
            {
                title = "Installation did not complete";
            }

            var panel = new StackPanel();

            panel.Children.Add(BuildBanner(
                title,
                "An error occurred while running the requested setup action. Review the details and suggestions below, then retry or adjust your choices.",
                _palette.DangerSoftBg,
                _palette.DangerBorder,
                BuildCircleIcon(_palette.Danger, _palette.DangerText, "M 6,6 L 14,14 M 14,6 L 6,14")));

            panel.Children.Add(BuildErrorDetailsCard(_lastErrorMessage));

            // Actionable recovery guidance
            var tipsCard = CreateCard(new Thickness(16, 14, 16, 14));
            tipsCard.Margin = new Thickness(0, 12, 0, 0);
            var tips = new StackPanel();
            tips.Children.Add(CreateSectionTitle("Suggested steps before retrying"));

            List<string> hints = BuildFailureHints(_activeAction, _lastErrorMessage, _lastSubmittedNewHosts);
            for (int i = 0; i < hints.Count; i++)
            {
                tips.Children.Add(BuildBullet(hints[i]));
            }

            tipsCard.Child = tips;
            panel.Children.Add(tipsCard);

            var backBtn = CreateButton("_Back", _secondaryButtonStyle, false, false, (s, e) =>
            {
                if (_activeAction == "uninstall")
                {
                    ShowUninstallConfirmPage();
                }
                else
                {
                    ShowConfigurePage();
                }
            });
            var closeBtn = CreateButton("_Close", _secondaryButtonStyle, false, true, (s, e) => Close());
            var retryBtn = CreateButton("_Retry", _primaryButtonStyle, true, false, async (s, e) =>
            {
                await RunActionAsync(_activeAction, _lastSubmittedNewHosts);
            });

            SetPageContent(panel, retryBtn);
            SetFooter("Action failed. Fix the issue above and click Retry.", new Button[] { backBtn, closeBtn, retryBtn });
        }

        private void ShowSuccessPage()
        {
            _currentPage = WizardPage.Success;
            UpdateStepIndicator(3);

            bool isUninstall = (_activeAction == "uninstall");
            string ver = FormatVersion(_detect.Version);
            string title;
            string subtitle;

            if (_activeAction == "update")
            {
                title = ver.Length > 0 ? "Namedrop updated to " + ver : "Namedrop updated";
                subtitle = "Your installation has been updated in place with your state and existing integrations preserved.";
            }
            else if (_activeAction == "repair")
            {
                title = "Namedrop repaired";
                subtitle = "Namedrop files have been verified and repaired.";
            }
            else if (isUninstall)
            {
                title = "Namedrop uninstalled";
                subtitle = "Namedrop program files and host integrations have been removed. Your saved state was kept.";
            }
            else
            {
                title = ver.Length > 0 ? "Namedrop " + ver + " installed" : "Namedrop installed";
                subtitle = "Namedrop is ready to use on your account without administrator privileges.";
            }

            var panel = new StackPanel();

            panel.Children.Add(BuildBanner(
                title,
                subtitle,
                _palette.SuccessSoftBg,
                _palette.SuccessBorder,
                BuildCircleIcon(_palette.Success, _palette.AccentText, "M 5.5,10.2 L 8.5,13.2 L 14.5,7")));

            // Summary card
            var summaryCard = CreateCard(new Thickness(16, 12, 16, 12));
            summaryCard.Margin = new Thickness(0, 14, 0, 0);
            var grid = new Grid();
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

            int row = 0;
            if (!isUninstall)
            {
                grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                AddKeyValueRow(grid, row++, "Install location", string.IsNullOrEmpty(_detect.Dest) ? "(Per-user directory)" : _detect.Dest, true);

                if (ver.Length > 0)
                {
                    grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                    AddKeyValueRow(grid, row++, "Version", ver, false);
                }

                if (_lastSubmittedNewHosts.Count > 0)
                {
                    grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                    AddKeyValueRow(grid, row++, "Newly registered", FormatHostIdList(_lastSubmittedNewHosts) + " (includes Claude Code & Codex hooks)", false);
                }

                List<string> preserved = GetOrderedRegisteredHosts();
                if (preserved.Count > 0)
                {
                    grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                    AddKeyValueRow(grid, row++, "Preserved hosts", FormatHostIdList(preserved), false);
                }
                else if (_lastSubmittedNewHosts.Count == 0)
                {
                    grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                    AddKeyValueRow(grid, row++, "Registered hosts", "None yet (rerun Setup anytime to register a host)", false);
                }
            }
            else
            {
                grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                AddKeyValueRow(grid, row++, "Removed files", string.IsNullOrEmpty(_detect.Dest) ? "Namedrop program files" : _detect.Dest, true);

                grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                AddKeyValueRow(grid, row++, "Host integrations", "Removed automatically", false);

                grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                AddKeyValueRow(grid, row++, "Namedrop state", "Kept (names, groups, personas, and message history preserved)", false);
            }

            summaryCard.Child = grid;
            panel.Children.Add(summaryCard);

            // Next steps card
            var nextCard = CreateCard(new Thickness(16, 14, 16, 14));
            nextCard.Margin = new Thickness(0, 12, 0, 0);
            var nextStack = new StackPanel();
            nextStack.Children.Add(CreateSectionTitle("Next steps"));

            if (isUninstall)
            {
                nextStack.Children.Add(BuildBullet("Restart any open Claude Code, Codex, Rex, or Herdr sessions that previously loaded Namedrop."));
                nextStack.Children.Add(BuildBullet("Your saved names, groups, personas, and message history remain intact if you decide to reinstall later."));
                nextStack.Children.Add(BuildBullet("To reinstall Namedrop anytime, simply run Namedrop Setup again."));
            }
            else
            {
                HashSet<string> activeHosts = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                foreach (string id in _detect.Registered)
                {
                    activeHosts.Add(id);
                }
                foreach (string id in _lastSubmittedNewHosts)
                {
                    activeHosts.Add(id);
                }

                bool anyKnownActiveHost = false;
                for (int i = 0; i < SupportedHosts.Length; i++)
                {
                    if (activeHosts.Contains(SupportedHosts[i].Id))
                    {
                        anyKnownActiveHost = true;
                        break;
                    }
                }

                nextStack.Children.Add(BuildBullet("Start fresh Claude Code or Codex sessions so agents load the updated Namedrop hooks and instructions."));

                if (anyKnownActiveHost)
                {
                    for (int i = 0; i < SupportedHosts.Length; i++)
                    {
                        if (activeHosts.Contains(SupportedHosts[i].Id))
                        {
                            nextStack.Children.Add(BuildBullet(SupportedHosts[i].Name + ": " + SupportedHosts[i].NextStep));
                        }
                    }
                }
                else
                {
                    nextStack.Children.Add(BuildBullet("No terminal host is registered yet. Rerun Namedrop Setup whenever you want to register Rex, Herdr Desktop, or Herdr TUI."));
                }

                nextStack.Children.Add(BuildBullet("Run \"namedrop doctor\" inside a workspace anytime to verify setup health and troubleshoot deliveries."));
                nextStack.Children.Add(BuildBullet("To update Namedrop in the future, download and run the latest Namedrop Setup."));
            }

            nextCard.Child = nextStack;
            panel.Children.Add(nextCard);

            // Collapsible stdout output
            if (!string.IsNullOrWhiteSpace(_lastStdout))
            {
                panel.Children.Add(BuildOutputExpander(_lastStdout));
            }

            var finishBtn = CreateButton("_Finish", _primaryButtonStyle, true, true, (s, e) => Close());

            SetPageContent(panel, finishBtn);
            SetFooter("Setup completed successfully.", new Button[] { finishBtn });
        }

        // ------------------------------------------------------------------
        // Shared UI Components
        // ------------------------------------------------------------------

        private Border CreateCard(Thickness padding)
        {
            return new Border
            {
                Background = _palette.CardBg,
                BorderBrush = _palette.CardBorder,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(8),
                Padding = padding
            };
        }

        private TextBlock CreateSectionTitle(string text)
        {
            return new TextBlock
            {
                Text = text,
                FontSize = 14,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                Margin = new Thickness(0, 0, 0, 4)
            };
        }

        private Border BuildPill(string text, Brush background, Brush foreground)
        {
            return new Border
            {
                Background = background,
                BorderBrush = _palette.HighContrast ? _palette.CardBorder : Brushes.Transparent,
                BorderThickness = new Thickness(_palette.HighContrast ? 1 : 0),
                CornerRadius = new CornerRadius(10),
                Padding = new Thickness(8, 2, 8, 2),
                VerticalAlignment = VerticalAlignment.Center,
                Child = new TextBlock
                {
                    Text = text,
                    FontSize = 11.5,
                    FontWeight = FontWeights.SemiBold,
                    Foreground = foreground
                }
            };
        }

        private Border BuildBanner(string title, string body, Brush bg, Brush border, UIElement icon)
        {
            var box = new Border
            {
                Background = bg,
                BorderBrush = border,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(8),
                Padding = new Thickness(16, 14, 16, 14)
            };

            var grid = new Grid();
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

            if (icon != null)
            {
                var iconHost = new ContentControl
                {
                    Focusable = false,
                    Content = icon,
                    VerticalAlignment = VerticalAlignment.Top,
                    Margin = new Thickness(0, 2, 12, 0)
                };
                Grid.SetColumn(iconHost, 0);
                grid.Children.Add(iconHost);
            }

            var textStack = new StackPanel();
            textStack.Children.Add(new TextBlock
            {
                Text = title,
                FontSize = 16,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap
            });
            textStack.Children.Add(new TextBlock
            {
                Text = body,
                FontSize = 13,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 3, 0, 0)
            });
            Grid.SetColumn(textStack, 1);
            grid.Children.Add(textStack);

            box.Child = grid;
            return box;
        }

        private UIElement BuildCircleIcon(Brush circleFill, Brush strokeBrush, string pathData)
        {
            var grid = new Grid
            {
                Width = 22,
                Height = 22
            };
            grid.Children.Add(new Ellipse
            {
                Width = 22,
                Height = 22,
                Fill = circleFill
            });

            var canvas = new Canvas
            {
                Width = 20,
                Height = 20
            };
            canvas.Children.Add(new Path
            {
                Data = Geometry.Parse(pathData),
                Stroke = strokeBrush,
                StrokeThickness = 2.0,
                StrokeStartLineCap = PenLineCap.Round,
                StrokeEndLineCap = PenLineCap.Round,
                StrokeLineJoin = PenLineJoin.Round
            });

            grid.Children.Add(new Viewbox
            {
                Width = 18,
                Height = 18,
                Stretch = Stretch.Uniform,
                Child = canvas
            });
            return grid;
        }

        private void AddKeyValueRow(Grid grid, int row, string label, string value, bool monospaceValue)
        {
            Thickness margin = row == 0 ? new Thickness(0) : new Thickness(0, 6, 0, 0);

            var lbl = new TextBlock
            {
                Text = label,
                FontSize = 12.5,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextSecondary,
                Margin = new Thickness(0, margin.Top, 14, 0),
                VerticalAlignment = VerticalAlignment.Top
            };
            Grid.SetRow(lbl, row);
            Grid.SetColumn(lbl, 0);
            grid.Children.Add(lbl);

            var val = new TextBlock
            {
                Text = value,
                FontSize = monospaceValue ? 12 : 12.5,
                FontFamily = monospaceValue ? MonoFont : UiFont,
                Foreground = _palette.TextPrimary,
                TextWrapping = TextWrapping.Wrap,
                Margin = margin,
                VerticalAlignment = VerticalAlignment.Top
            };
            Grid.SetRow(val, row);
            Grid.SetColumn(val, 1);
            grid.Children.Add(val);
        }

        private UIElement BuildBullet(string text)
        {
            var grid = new Grid
            {
                Margin = new Thickness(0, 5, 0, 0)
            };
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

            var dot = new TextBlock
            {
                Text = "\u2022",
                FontSize = 14,
                FontWeight = FontWeights.Bold,
                Foreground = _palette.Accent,
                Margin = new Thickness(2, -1, 8, 0),
                VerticalAlignment = VerticalAlignment.Top
            };
            Grid.SetColumn(dot, 0);
            grid.Children.Add(dot);

            var body = new TextBlock
            {
                Text = text,
                FontSize = 12.5,
                Foreground = _palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap
            };
            Grid.SetColumn(body, 1);
            grid.Children.Add(body);
            return grid;
        }

        private Border BuildErrorDetailsCard(string errorMessage)
        {
            var card = CreateCard(new Thickness(14, 12, 14, 12));
            card.Margin = new Thickness(0, 14, 0, 0);

            var stack = new StackPanel();
            var headerGrid = new Grid();
            headerGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            headerGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            var title = CreateSectionTitle("Error details");
            title.VerticalAlignment = VerticalAlignment.Center;
            title.Margin = new Thickness(0);
            Grid.SetColumn(title, 0);
            headerGrid.Children.Add(title);

            Button copyBtn = null;
            copyBtn = CreateButton("Copy error", _secondaryButtonStyle, false, false, (s, e) =>
            {
                TryCopyToClipboard(errorMessage, copyBtn, "Copy error");
            });
            copyBtn.MinHeight = 28;
            copyBtn.MinWidth = 84;
            copyBtn.Padding = new Thickness(10, 4, 10, 4);
            copyBtn.FontSize = 12;
            Grid.SetColumn(copyBtn, 1);
            headerGrid.Children.Add(copyBtn);

            stack.Children.Add(headerGrid);

            var box = new TextBox
            {
                Text = string.IsNullOrWhiteSpace(errorMessage) ? "An unknown error occurred." : errorMessage,
                IsReadOnly = true,
                TextWrapping = TextWrapping.Wrap,
                FontFamily = MonoFont,
                FontSize = 12,
                Foreground = _palette.TextPrimary,
                Background = _palette.CodeBg,
                BorderBrush = _palette.CardBorder,
                BorderThickness = new Thickness(1),
                Padding = new Thickness(10, 8, 10, 8),
                MaxHeight = 160,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
                HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
                Margin = new Thickness(0, 8, 0, 0)
            };
            AutomationProperties.SetName(box, "Error details");
            stack.Children.Add(box);

            card.Child = stack;
            return card;
        }

        private Border BuildOutputExpander(string stdout)
        {
            var card = CreateCard(new Thickness(14, 10, 14, 10));
            card.Margin = new Thickness(0, 12, 0, 0);

            var inner = new StackPanel { Margin = new Thickness(0, 8, 0, 0) };

            var box = new TextBox
            {
                Text = stdout.TrimEnd(),
                IsReadOnly = true,
                TextWrapping = TextWrapping.Wrap,
                FontFamily = MonoFont,
                FontSize = 11.5,
                Foreground = _palette.TextPrimary,
                Background = _palette.CodeBg,
                BorderBrush = _palette.CardBorder,
                BorderThickness = new Thickness(1),
                Padding = new Thickness(10, 8, 10, 8),
                MaxHeight = 150,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
                HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled
            };
            AutomationProperties.SetName(box, "Setup command output");
            inner.Children.Add(box);

            Button copyBtn = null;
            copyBtn = CreateButton("Copy output", _secondaryButtonStyle, false, false, (s, e) =>
            {
                TryCopyToClipboard(stdout, copyBtn, "Copy output");
            });
            copyBtn.HorizontalAlignment = HorizontalAlignment.Right;
            copyBtn.MinHeight = 28;
            copyBtn.MinWidth = 92;
            copyBtn.Padding = new Thickness(10, 4, 10, 4);
            copyBtn.FontSize = 12;
            copyBtn.Margin = new Thickness(0, 8, 0, 0);
            inner.Children.Add(copyBtn);

            var expander = new Expander
            {
                Header = "Show setup output",
                FontSize = 12.5,
                FontWeight = FontWeights.SemiBold,
                Foreground = _palette.TextPrimary,
                IsExpanded = false,
                Content = inner
            };

            card.Child = expander;
            return card;
        }

        private Button CreateButton(string content, Style style, bool isDefault, bool isCancel, RoutedEventHandler onClick)
        {
            var btn = new Button
            {
                Content = content,
                Style = style,
                IsDefault = isDefault,
                IsCancel = isCancel
            };
            if (onClick != null)
            {
                btn.Click += onClick;
            }
            return btn;
        }

        private Button CreateDisabledCloseButton()
        {
            var btn = new Button
            {
                Content = "Close",
                Style = _secondaryButtonStyle,
                IsEnabled = false
            };
            return btn;
        }

        private void SetPageContent(UIElement content, IInputElement focusTarget)
        {
            _pageHost.Content = content;
            _contentScroll.ScrollToTop();

            if (focusTarget != null)
            {
                Dispatcher.BeginInvoke(DispatcherPriority.Input, new Action(() =>
                {
                    if (focusTarget.Focusable)
                    {
                        focusTarget.Focus();
                    }
                }));
            }
        }

        private void SetFooter(string status, Button[] buttons)
        {
            _footerStatusText.Text = status ?? string.Empty;
            _footerStatusText.Foreground = _palette.TextMuted;

            _footerButtonsPanel.Children.Clear();
            if (buttons == null)
            {
                return;
            }
            for (int i = 0; i < buttons.Length; i++)
            {
                if (i > 0)
                {
                    buttons[i].Margin = new Thickness(8, 0, 0, 0);
                }
                _footerButtonsPanel.Children.Add(buttons[i]);
            }
        }

        // ------------------------------------------------------------------
        // Helpers
        // ------------------------------------------------------------------

        private List<string> GetOrderedSelectedNewHosts()
        {
            var result = new List<string>();
            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                string id = SupportedHosts[i].Id;
                if (!_detect.IsRegistered(id) && _selectedNewHosts.Contains(id))
                {
                    result.Add(id);
                }
            }
            return result;
        }

        private List<string> GetOrderedRegisteredHosts()
        {
            var result = new List<string>();
            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                string id = SupportedHosts[i].Id;
                if (_detect.IsRegistered(id))
                {
                    result.Add(id);
                }
            }
            return result;
        }

        private bool HasAnyRegisteredHost()
        {
            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                if (_detect.IsRegistered(SupportedHosts[i].Id))
                {
                    return true;
                }
            }
            return false;
        }

        private static string JoinHostIds(List<string> ids)
        {
            if (ids == null || ids.Count == 0)
            {
                return string.Empty;
            }
            return string.Join(",", ids.ToArray());
        }

        private static string FormatHostList(HashSet<string> ids, string emptyText)
        {
            var list = new List<string>();
            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                if (ids.Contains(SupportedHosts[i].Id))
                {
                    list.Add(SupportedHosts[i].Name);
                }
            }
            if (list.Count == 0)
            {
                return emptyText;
            }
            return string.Join(", ", list.ToArray());
        }

        private static string FormatHostIdList(List<string> ids)
        {
            var names = new List<string>();
            for (int i = 0; i < ids.Count; i++)
            {
                names.Add(HostDisplayName(ids[i]));
            }
            return string.Join(", ", names.ToArray());
        }

        private static string HostDisplayName(string id)
        {
            for (int i = 0; i < SupportedHosts.Length; i++)
            {
                if (string.Equals(SupportedHosts[i].Id, id, StringComparison.OrdinalIgnoreCase))
                {
                    return SupportedHosts[i].Name;
                }
            }
            return id;
        }

        private static string FormatVersion(string raw)
        {
            if (string.IsNullOrWhiteSpace(raw))
            {
                return string.Empty;
            }
            string trimmed = raw.Trim();
            if (trimmed.StartsWith("v", StringComparison.OrdinalIgnoreCase))
            {
                return trimmed;
            }
            return "v" + trimmed;
        }

        private static string CapitalizeAction(string action)
        {
            if (string.IsNullOrEmpty(action))
            {
                return "Setup";
            }
            return char.ToUpperInvariant(action[0]) + action.Substring(1);
        }

        private static string ExtractExceptionMessage(Exception ex)
        {
            if (ex == null)
            {
                return "An unknown error occurred.";
            }
            var sb = new StringBuilder();
            Exception current = ex;
            int depth = 0;
            while (current != null && depth < 5)
            {
                var agg = current as AggregateException;
                if (agg != null && agg.InnerExceptions != null && agg.InnerExceptions.Count > 0)
                {
                    current = agg.InnerExceptions[0];
                    depth++;
                    continue;
                }

                string msg = current.Message;
                if (!string.IsNullOrWhiteSpace(msg))
                {
                    if (sb.Length > 0)
                    {
                        sb.AppendLine();
                        sb.Append("Caused by: ");
                    }
                    sb.Append(msg.Trim());
                }
                current = current.InnerException;
                depth++;
            }
            return sb.Length > 0 ? sb.ToString() : ex.ToString();
        }

        private static List<string> BuildFailureHints(string action, string message, List<string> selectedNewHosts)
        {
            var hints = new List<string>();
            string lower = (message ?? string.Empty).ToLowerInvariant();

            if (lower.IndexOf("in use", StringComparison.Ordinal) >= 0 ||
                lower.IndexOf("lock", StringComparison.Ordinal) >= 0 ||
                lower.IndexOf("access", StringComparison.Ordinal) >= 0 ||
                lower.IndexOf("denied", StringComparison.Ordinal) >= 0 ||
                lower.IndexOf("sharing", StringComparison.Ordinal) >= 0)
            {
                hints.Add("Close any running Namedrop popups, Channels servers, Rex, or Herdr processes that may be using files in the installation folder, then click Retry.");
            }
            else
            {
                hints.Add("Close any running Namedrop, Rex, or Herdr processes that might hold open files, then click Retry.");
            }

            if (selectedNewHosts != null && selectedNewHosts.Count > 0 && action != "uninstall")
            {
                hints.Add("If a terminal host registration failed (" + FormatHostIdList(selectedNewHosts) + "), verify that the host is installed and reachable, or click Back to uncheck it and complete the base installation first.");
            }

            if (action == "uninstall")
            {
                hints.Add("If managed files were edited manually, inspect the installation directory before retrying. Your Namedrop state will remain preserved.");
            }
            else
            {
                hints.Add("Confirm you have write permission and available disk space in your local user folder.");
            }

            return hints;
        }

        private void TryCopyToClipboard(string text, Button button, string defaultLabel)
        {
            if (string.IsNullOrEmpty(text))
            {
                return;
            }
            try
            {
                Clipboard.SetText(text);
                if (button != null)
                {
                    button.Content = "Copied!";
                    var timer = new DispatcherTimer
                    {
                        Interval = TimeSpan.FromSeconds(1.8)
                    };
                    timer.Tick += (s, e) =>
                    {
                        timer.Stop();
                        button.Content = defaultLabel;
                    };
                    timer.Start();
                }
            }
            catch
            {
                // Ignore transient clipboard lock errors from other Windows apps.
            }
        }

        // ------------------------------------------------------------------
        // Programmatic WPF Styles (No XAML)
        // ------------------------------------------------------------------

        private Style BuildFocusVisualStyle()
        {
            var style = new Style(typeof(Control));
            var template = new ControlTemplate(typeof(Control));

            var bd = new FrameworkElementFactory(typeof(Border));
            bd.SetValue(Border.BorderBrushProperty, _palette.FocusRing);
            bd.SetValue(Border.BorderThicknessProperty, new Thickness(2));
            bd.SetValue(Border.CornerRadiusProperty, new CornerRadius(7));
            bd.SetValue(FrameworkElement.MarginProperty, new Thickness(-2));
            bd.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            template.VisualTree = bd;
            style.Setters.Add(new Setter(Control.TemplateProperty, template));
            return style;
        }

        private Style BuildButtonStyle(
            Brush background,
            Brush foreground,
            Brush borderBrush,
            Brush hoverBackground,
            Brush hoverBorder,
            Brush pressedBackground,
            Brush disabledBackground,
            Brush disabledForeground,
            Brush disabledBorder,
            double minWidth,
            Thickness padding)
        {
            var style = new Style(typeof(Button));
            style.Setters.Add(new Setter(Control.BackgroundProperty, background));
            style.Setters.Add(new Setter(Control.ForegroundProperty, foreground));
            style.Setters.Add(new Setter(Control.BorderBrushProperty, borderBrush));
            style.Setters.Add(new Setter(Control.BorderThicknessProperty, new Thickness(1)));
            style.Setters.Add(new Setter(Control.PaddingProperty, padding));
            style.Setters.Add(new Setter(FrameworkElement.MinWidthProperty, minWidth));
            style.Setters.Add(new Setter(FrameworkElement.MinHeightProperty, 36.0));
            style.Setters.Add(new Setter(Control.FontSizeProperty, 13.0));
            style.Setters.Add(new Setter(Control.FontWeightProperty, FontWeights.SemiBold));
            style.Setters.Add(new Setter(FrameworkElement.CursorProperty, Cursors.Hand));
            style.Setters.Add(new Setter(Control.HorizontalContentAlignmentProperty, HorizontalAlignment.Center));
            style.Setters.Add(new Setter(Control.VerticalContentAlignmentProperty, VerticalAlignment.Center));
            style.Setters.Add(new Setter(FrameworkElement.FocusVisualStyleProperty, _focusVisualStyle));

            var template = new ControlTemplate(typeof(Button));

            var bd = new FrameworkElementFactory(typeof(Border), "Bd");
            bd.SetValue(Border.BackgroundProperty, new TemplateBindingExtension(Control.BackgroundProperty));
            bd.SetValue(Border.BorderBrushProperty, new TemplateBindingExtension(Control.BorderBrushProperty));
            bd.SetValue(Border.BorderThicknessProperty, new TemplateBindingExtension(Control.BorderThicknessProperty));
            bd.SetValue(Border.CornerRadiusProperty, new CornerRadius(6));
            bd.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            var cp = new FrameworkElementFactory(typeof(ContentPresenter));
            cp.SetValue(ContentPresenter.RecognizesAccessKeyProperty, true);
            cp.SetValue(FrameworkElement.MarginProperty, new TemplateBindingExtension(Control.PaddingProperty));
            cp.SetValue(FrameworkElement.HorizontalAlignmentProperty, new TemplateBindingExtension(Control.HorizontalContentAlignmentProperty));
            cp.SetValue(FrameworkElement.VerticalAlignmentProperty, new TemplateBindingExtension(Control.VerticalContentAlignmentProperty));

            bd.AppendChild(cp);
            template.VisualTree = bd;

            var hoverTrigger = new Trigger { Property = UIElement.IsMouseOverProperty, Value = true };
            hoverTrigger.Setters.Add(new Setter(Border.BackgroundProperty, hoverBackground, "Bd"));
            hoverTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, hoverBorder, "Bd"));
            if (_palette.HighContrast)
            {
                hoverTrigger.Setters.Add(new Setter(Control.ForegroundProperty, SystemColors.HighlightTextBrush));
            }
            template.Triggers.Add(hoverTrigger);

            var pressedTrigger = new Trigger { Property = ButtonBase.IsPressedProperty, Value = true };
            pressedTrigger.Setters.Add(new Setter(Border.BackgroundProperty, pressedBackground, "Bd"));
            pressedTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, hoverBorder, "Bd"));
            template.Triggers.Add(pressedTrigger);

            var disabledTrigger = new Trigger { Property = UIElement.IsEnabledProperty, Value = false };
            disabledTrigger.Setters.Add(new Setter(Border.BackgroundProperty, disabledBackground, "Bd"));
            disabledTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, disabledBorder, "Bd"));
            disabledTrigger.Setters.Add(new Setter(Control.ForegroundProperty, disabledForeground));
            template.Triggers.Add(disabledTrigger);

            style.Setters.Add(new Setter(Control.TemplateProperty, template));
            return style;
        }

        private Style BuildHostCheckBoxStyle()
        {
            var style = new Style(typeof(CheckBox));
            style.Setters.Add(new Setter(Control.BackgroundProperty, _palette.CardBg));
            style.Setters.Add(new Setter(Control.BorderBrushProperty, _palette.CardBorder));
            style.Setters.Add(new Setter(Control.ForegroundProperty, _palette.TextPrimary));
            style.Setters.Add(new Setter(Control.HorizontalContentAlignmentProperty, HorizontalAlignment.Stretch));
            style.Setters.Add(new Setter(Control.VerticalContentAlignmentProperty, VerticalAlignment.Center));
            style.Setters.Add(new Setter(FrameworkElement.CursorProperty, Cursors.Hand));
            style.Setters.Add(new Setter(FrameworkElement.MarginProperty, new Thickness(0, 0, 0, 8)));
            style.Setters.Add(new Setter(FrameworkElement.FocusVisualStyleProperty, _focusVisualStyle));

            var template = new ControlTemplate(typeof(CheckBox));

            var cardBd = new FrameworkElementFactory(typeof(Border), "CardBd");
            cardBd.SetValue(Border.BackgroundProperty, _palette.CardBg);
            cardBd.SetValue(Border.BorderBrushProperty, _palette.CardBorder);
            cardBd.SetValue(Border.BorderThicknessProperty, new Thickness(1.5));
            cardBd.SetValue(Border.CornerRadiusProperty, new CornerRadius(8));
            cardBd.SetValue(Border.PaddingProperty, new Thickness(14, 12, 14, 12));
            cardBd.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            var dock = new FrameworkElementFactory(typeof(DockPanel));
            dock.SetValue(DockPanel.LastChildFillProperty, true);

            var boxBd = new FrameworkElementFactory(typeof(Border), "BoxBd");
            boxBd.SetValue(DockPanel.DockProperty, Dock.Left);
            boxBd.SetValue(FrameworkElement.WidthProperty, 18.0);
            boxBd.SetValue(FrameworkElement.HeightProperty, 18.0);
            boxBd.SetValue(Border.CornerRadiusProperty, new CornerRadius(4));
            boxBd.SetValue(Border.BorderThicknessProperty, new Thickness(1.5));
            boxBd.SetValue(Border.BorderBrushProperty, _palette.CheckboxBorder);
            boxBd.SetValue(Border.BackgroundProperty, _palette.CardBg);
            boxBd.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Top);
            boxBd.SetValue(FrameworkElement.MarginProperty, new Thickness(0, 2, 12, 0));
            boxBd.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            var checkMark = new FrameworkElementFactory(typeof(Path), "CheckMark");
            checkMark.SetValue(Path.DataProperty, Geometry.Parse("M 2.5,7.2 L 5.6,10.3 L 11.5,3.8"));
            checkMark.SetValue(Shape.StrokeProperty, _palette.AccentText);
            checkMark.SetValue(Shape.StrokeThicknessProperty, 2.0);
            checkMark.SetValue(Shape.StrokeStartLineCapProperty, PenLineCap.Round);
            checkMark.SetValue(Shape.StrokeEndLineCapProperty, PenLineCap.Round);
            checkMark.SetValue(Shape.StrokeLineJoinProperty, PenLineJoin.Round);
            checkMark.SetValue(FrameworkElement.WidthProperty, 14.0);
            checkMark.SetValue(FrameworkElement.HeightProperty, 14.0);
            checkMark.SetValue(Shape.StretchProperty, Stretch.None);
            checkMark.SetValue(FrameworkElement.HorizontalAlignmentProperty, HorizontalAlignment.Center);
            checkMark.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Center);
            checkMark.SetValue(UIElement.VisibilityProperty, Visibility.Collapsed);

            boxBd.AppendChild(checkMark);
            dock.AppendChild(boxBd);

            var cp = new FrameworkElementFactory(typeof(ContentPresenter));
            cp.SetValue(ContentPresenter.RecognizesAccessKeyProperty, true);
            cp.SetValue(FrameworkElement.HorizontalAlignmentProperty, HorizontalAlignment.Stretch);
            cp.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Center);
            dock.AppendChild(cp);

            cardBd.AppendChild(dock);
            template.VisualTree = cardBd;

            var hoverTrigger = new Trigger { Property = UIElement.IsMouseOverProperty, Value = true };
            hoverTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.CardHoverBg, "CardBd"));
            hoverTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.CardHoverBorder, "CardBd"));
            hoverTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.Accent, "BoxBd"));
            template.Triggers.Add(hoverTrigger);

            var checkedTrigger = new Trigger { Property = ToggleButton.IsCheckedProperty, Value = true };
            checkedTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.AccentSoftBg, "CardBd"));
            checkedTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.Accent, "CardBd"));
            checkedTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.Accent, "BoxBd"));
            checkedTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.Accent, "BoxBd"));
            checkedTrigger.Setters.Add(new Setter(UIElement.VisibilityProperty, Visibility.Visible, "CheckMark"));
            template.Triggers.Add(checkedTrigger);

            var disabledTrigger = new Trigger { Property = UIElement.IsEnabledProperty, Value = false };
            disabledTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.SurfaceMuted, "CardBd"));
            disabledTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.CardBorder, "CardBd"));
            disabledTrigger.Setters.Add(new Setter(UIElement.OpacityProperty, 0.7, "BoxBd"));
            template.Triggers.Add(disabledTrigger);

            var registeredTrigger = new MultiTrigger();
            registeredTrigger.Conditions.Add(new Condition(ToggleButton.IsCheckedProperty, true));
            registeredTrigger.Conditions.Add(new Condition(UIElement.IsEnabledProperty, false));
            registeredTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.RegisteredCardBg, "CardBd"));
            registeredTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.RegisteredCardBorder, "CardBd"));
            registeredTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.RegisteredCheckBg, "BoxBd"));
            registeredTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, _palette.RegisteredCheckBg, "BoxBd"));
            registeredTrigger.Setters.Add(new Setter(UIElement.OpacityProperty, 1.0, "BoxBd"));
            registeredTrigger.Setters.Add(new Setter(UIElement.VisibilityProperty, Visibility.Visible, "CheckMark"));
            template.Triggers.Add(registeredTrigger);

            style.Setters.Add(new Setter(Control.TemplateProperty, template));
            return style;
        }

        private Style BuildMaintenanceRadioStyle(bool isDanger)
        {
            Brush activeBorder = isDanger ? _palette.Danger : _palette.Accent;
            Brush activeSoftBg = isDanger ? _palette.DangerSoftBg : _palette.AccentSoftBg;
            Brush hoverBorder = isDanger ? _palette.DangerBorder : _palette.CardHoverBorder;
            Brush dotFill = isDanger ? _palette.DangerText : _palette.AccentText;

            var style = new Style(typeof(RadioButton));
            style.Setters.Add(new Setter(Control.BackgroundProperty, _palette.CardBg));
            style.Setters.Add(new Setter(Control.BorderBrushProperty, _palette.CardBorder));
            style.Setters.Add(new Setter(Control.ForegroundProperty, _palette.TextPrimary));
            style.Setters.Add(new Setter(Control.HorizontalContentAlignmentProperty, HorizontalAlignment.Stretch));
            style.Setters.Add(new Setter(Control.VerticalContentAlignmentProperty, VerticalAlignment.Center));
            style.Setters.Add(new Setter(FrameworkElement.CursorProperty, Cursors.Hand));
            style.Setters.Add(new Setter(FrameworkElement.MarginProperty, new Thickness(0, 0, 0, 10)));
            style.Setters.Add(new Setter(FrameworkElement.FocusVisualStyleProperty, _focusVisualStyle));

            var template = new ControlTemplate(typeof(RadioButton));

            var cardBd = new FrameworkElementFactory(typeof(Border), "CardBd");
            cardBd.SetValue(Border.BackgroundProperty, _palette.CardBg);
            cardBd.SetValue(Border.BorderBrushProperty, _palette.CardBorder);
            cardBd.SetValue(Border.BorderThicknessProperty, new Thickness(1.5));
            cardBd.SetValue(Border.CornerRadiusProperty, new CornerRadius(8));
            cardBd.SetValue(Border.PaddingProperty, new Thickness(14, 12, 14, 12));
            cardBd.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            var dock = new FrameworkElementFactory(typeof(DockPanel));
            dock.SetValue(DockPanel.LastChildFillProperty, true);

            var outerDot = new FrameworkElementFactory(typeof(Border), "RadioOuter");
            outerDot.SetValue(DockPanel.DockProperty, Dock.Left);
            outerDot.SetValue(FrameworkElement.WidthProperty, 18.0);
            outerDot.SetValue(FrameworkElement.HeightProperty, 18.0);
            outerDot.SetValue(Border.CornerRadiusProperty, new CornerRadius(9));
            outerDot.SetValue(Border.BorderThicknessProperty, new Thickness(1.5));
            outerDot.SetValue(Border.BorderBrushProperty, _palette.CheckboxBorder);
            outerDot.SetValue(Border.BackgroundProperty, _palette.CardBg);
            outerDot.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Top);
            outerDot.SetValue(FrameworkElement.MarginProperty, new Thickness(0, 2, 12, 0));
            outerDot.SetValue(UIElement.SnapsToDevicePixelsProperty, true);

            var innerDot = new FrameworkElementFactory(typeof(Ellipse), "RadioDot");
            innerDot.SetValue(FrameworkElement.WidthProperty, 7.0);
            innerDot.SetValue(FrameworkElement.HeightProperty, 7.0);
            innerDot.SetValue(Shape.FillProperty, dotFill);
            innerDot.SetValue(FrameworkElement.HorizontalAlignmentProperty, HorizontalAlignment.Center);
            innerDot.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Center);
            innerDot.SetValue(UIElement.VisibilityProperty, Visibility.Collapsed);

            outerDot.AppendChild(innerDot);
            dock.AppendChild(outerDot);

            var cp = new FrameworkElementFactory(typeof(ContentPresenter));
            cp.SetValue(ContentPresenter.RecognizesAccessKeyProperty, true);
            cp.SetValue(FrameworkElement.HorizontalAlignmentProperty, HorizontalAlignment.Stretch);
            cp.SetValue(FrameworkElement.VerticalAlignmentProperty, VerticalAlignment.Center);
            dock.AppendChild(cp);

            cardBd.AppendChild(dock);
            template.VisualTree = cardBd;

            var hoverTrigger = new Trigger { Property = UIElement.IsMouseOverProperty, Value = true };
            hoverTrigger.Setters.Add(new Setter(Border.BackgroundProperty, _palette.CardHoverBg, "CardBd"));
            hoverTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, hoverBorder, "CardBd"));
            hoverTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, activeBorder, "RadioOuter"));
            template.Triggers.Add(hoverTrigger);

            var checkedTrigger = new Trigger { Property = ToggleButton.IsCheckedProperty, Value = true };
            checkedTrigger.Setters.Add(new Setter(Border.BackgroundProperty, activeSoftBg, "CardBd"));
            checkedTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, activeBorder, "CardBd"));
            checkedTrigger.Setters.Add(new Setter(Border.BackgroundProperty, activeBorder, "RadioOuter"));
            checkedTrigger.Setters.Add(new Setter(Border.BorderBrushProperty, activeBorder, "RadioOuter"));
            checkedTrigger.Setters.Add(new Setter(UIElement.VisibilityProperty, Visibility.Visible, "RadioDot"));
            template.Triggers.Add(checkedTrigger);

            style.Setters.Add(new Setter(Control.TemplateProperty, template));
            return style;
        }
    }
}
