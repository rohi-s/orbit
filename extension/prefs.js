/**
 * Orbit preferences.
 *
 * Every key in the gschema gets a row here. That is a deliberate rule, not tidiness: a
 * setting with no UI is a setting nobody discovers, and the schema's `<description>` is
 * where the *reason for the default* lives. The subtitles below are shortened versions of
 * those descriptions — if the two ever disagree, the schema is the one to trust.
 *
 * Runs in a separate process from the Shell (GNOME 45+), so nothing here can touch the
 * indicator directly; the extension watches `changed::` signals instead. That is also why
 * the shortcut row below only writes a string: the re-grab happens in the Shell, on the
 * `changed::clip-picker-hotkey` signal.
 */
import Adw from 'gi://Adw';
import Gtk from 'gi://Gtk';
import {ExtensionPreferences, gettext as _} from
    'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

export default class OrbitPrefs extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        const settings = this.getSettings();
        const page = new Adw.PreferencesPage();

        // ── indicator ───────────────────────────────────────────────────────
        const indicator = new Adw.PreferencesGroup({title: 'Indicator'});

        const battery = new Adw.SwitchRow({
            title: 'Show phone battery',
            subtitle: 'Drawn as an arc. Hidden until a battery plugin actually reports a ' +
                      'value — an unmeasured reading shows as nothing, never as 0%',
        });
        settings.bind('show-battery', battery, 'active', 0);
        indicator.add(battery);

        const effects = new Adw.SwitchRow({
            title: 'Animate state changes',
            subtitle: 'Charger flash, incoming-call ring, transfer pill. Off keeps every ' +
                      'state visible but static. The desktop-wide animation setting is ' +
                      'always honoured and always wins',
        });
        settings.bind('island-effects', effects, 'active', 0);
        indicator.add(effects);

        const poll = new Adw.SpinRow({
            title: 'Refresh interval',
            subtitle: 'Seconds between daemon queries. Lists inside the menu refresh on ' +
                      'open rather than on this timer',
            adjustment: new Gtk.Adjustment({lower: 2, upper: 120, step_increment: 1}),
        });
        settings.bind('poll-seconds', poll, 'value', 0);
        indicator.add(poll);

        page.add(indicator);

        // ── menu contents ───────────────────────────────────────────────────
        const menu = new Adw.PreferencesGroup({
            title: 'Menu',
            description: 'These switches control whether a whole section is drawn. None of ' +
                         'them can hide an individual notification, clipboard entry or ' +
                         'media session — the rule is demote only, never hide.',
        });

        const quick = new Adw.SwitchRow({
            title: 'Quick Settings grid',
            subtitle: 'Tap to fire, long-press to explain. Deliberately in Orbit\'s own ' +
                      'menu rather than GNOME\'s Quick Settings panel, which ' +
                      'just-perfection rearranges',
        });
        settings.bind('show-quick-settings', quick, 'active', 0);
        menu.add(quick);

        const media = new Adw.SwitchRow({
            title: 'Now playing',
            subtitle: 'Appears only while the phone reports a media session. Position is ' +
                      'extrapolated locally, so an idle row costs no traffic',
        });
        settings.bind('show-media', media, 'active', 0);
        menu.add(media);

        const notifications = new Adw.SwitchRow({
            title: 'Notifications',
            subtitle: 'Grouped by app, newest first. Low-class notifications sort last and ' +
                      'render dimmer; they are never removed from the list',
        });
        settings.bind('show-notifications', notifications, 'active', 0);
        menu.add(notifications);

        page.add(menu);

        // ── clipboard ───────────────────────────────────────────────────────
        const clipboard = new Adw.PreferencesGroup({title: 'Clipboard'});

        const clip = new Adw.SwitchRow({
            title: 'Forward clipboard to the daemon',
            subtitle: 'Off by default: Clipboard Indicator is installed and two ' +
                      'clipboard owners race each other. Disable it first. History and ' +
                      'phone-to-laptop sync work either way',
        });
        settings.bind('clipboard-sync', clip, 'active', 0);
        clipboard.add(clip);

        const history = new Adw.SwitchRow({
            title: 'Show clipboard history',
            subtitle: 'Fetched from the daemon when the submenu is opened, not on the ' +
                      'refresh timer',
        });
        settings.bind('show-clipboard-history', history, 'active', 0);
        clipboard.add(history);

        const items = new Adw.SpinRow({
            title: 'Entries to list',
            subtitle: 'The daemon keeps up to 200. Rows past this limit are counted in the ' +
                      'submenu rather than silently dropped',
            adjustment: new Gtk.Adjustment({lower: 3, upper: 50, step_increment: 1}),
        });
        settings.bind('clipboard-history-items', items, 'value', 0);
        clipboard.add(items);

        page.add(clipboard);

        // ── the Super+V picker ──────────────────────────────────────────────
        const picker = new Adw.PreferencesGroup({
            title: 'Clipboard picker',
            description: 'A floating list at the pointer: arrows or 1-9 to pick, Enter to ' +
                         'copy, Escape to dismiss. Picking puts the entry on the clipboard ' +
                         'ready for your own Ctrl+V — Orbit never injects a paste.',
        });

        const pickerOn = new Adw.SwitchRow({
            title: 'Enable the shortcut',
            subtitle: 'Registered only if nothing in GSettings already claims the key. ' +
                      'Mutter keeps one binding per combination and overwrites silently, ' +
                      'so Orbit declines rather than break an existing shortcut — the ' +
                      'reason then appears in the Orbit panel menu',
        });
        settings.bind('clip-picker', pickerOn, 'active', 0);
        picker.add(pickerOn);

        // An entry rather than a click-a-key capture widget. Capturing a keystroke needs a
        // Gtk.ShortcutController and a modal, and it would still have to round-trip through
        // this same string — the accelerator format is what GSettings stores and what
        // Main.wm.addKeybinding reads. Validated on apply, so a typo cannot leave the
        // extension with an unparseable binding and no shortcut at all.
        const hotkey = new Adw.EntryRow({
            title: 'Shortcut',
            text: settings.get_strv('clip-picker-hotkey')[0] ?? '',
            show_apply_button: true,
        });
        hotkey.connect('apply', () => {
            const accel = hotkey.text.trim();
            const [ok, keyval] = Gtk.accelerator_parse(accel);
            if (!ok || keyval === 0) {
                // Say so and put the stored value back, rather than writing something the
                // Shell will silently fail to bind.
                hotkey.add_css_class('error');
                hotkey.set_tooltip_text(
                    `"${accel}" is not an accelerator. The format is GTK's, e.g. ` +
                    '<Super>v or <Control><Alt>c');
                return;
            }
            hotkey.remove_css_class('error');
            hotkey.set_tooltip_text('');
            settings.set_strv('clip-picker-hotkey', [accel]);
        });
        // Keep the row honest if the key is changed elsewhere (gsettings, dconf-editor).
        const hotkeyId = settings.connect('changed::clip-picker-hotkey', () => {
            hotkey.text = settings.get_strv('clip-picker-hotkey')[0] ?? '';
        });
        window.connect('destroy', () => settings.disconnect(hotkeyId));
        picker.add(hotkey);

        page.add(picker);
        window.add(page);
    }
}
