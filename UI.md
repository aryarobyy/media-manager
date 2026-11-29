# Media Manager UI design

Use an adaptive library sidebar and a single, scrollable thumbnail grid. The sidebar switches between the current folder, albums, and tags. The active source name appears in the header. A slim control bar holds the All / Photos / Videos filter, item actions, and thumbnail size. Keep the existing recursive folder scan, path order, album/tag membership, and opening through the system default app.

## Layout

```text
Wide window (default 1100 x 700)
+--------------------+------------------------------------------------------+
| Library            |                  Pictures               [Open]   [x] |
+--------------------+------------------------------------------------------+
| Folder             | [All v]  [...]                          [#] --o----  |
| > Pictures         +------------------------------------------------------+
| Albums             | +----------+ +----------+ +----------+ +----------+  |
|   Weekend          | |          | |          | |          | |          |  |
|   + New album      | |  photo   | |  video   | |  photo   | |  photo   |  |
| Tags               | |          | |  > 0:42  | |          | |          |  |
|   family           | +----------+ +----------+ +----------+ +----------+  |
|                    | IMG_021.jpg   walk.mp4     IMG_024.jpg  IMG_027.jpg  |
+--------------------+------------------------------------------------------+

Compact window (at max-width: 680sp)
+----------------------------------------+
| [< Library]        Pictures  [Open][x]  |
+----------------------------------------+
| [All v]  [...]           [#] --o----    |
+----------------------------------------+
| +----------+ +----------+              |
| |  photo   | |  > 0:42  |              |
| +----------+ +----------+              |
| IMG_021.jpg   walk.mp4                 |
+----------------------------------------+
```

The header icon marked Open opens the folder picker and uses `folder-open-symbolic`. The ellipsis opens the same item menu as a secondary click and is insensitive until an item is selected. The sidebar is 200–240sp, using a 22% width fraction. Below the breakpoint, Library is a separate navigation page and the content header supplies the Back button. Start on the folder grid. Back preserves the selected source and filter. Activating any source row, including the currently selected one, opens its grid. A successful folder choice activates the folder and returns to content. Set a 360 × 420 logical-pixel minimum on the window so the compact controls fit.

## Widget tree

```text
adw::ApplicationWindow
└── adw::ToastOverlay
    └── adw::NavigationSplitView
        ├── adw::NavigationPage "Library"
        │   └── adw::ToolbarView
        │       ├── top: adw::HeaderBar
        │       └── content: gtk::ScrolledWindow
        │           └── gtk::ListBox.navigation-sidebar
        │               ├── Folder heading and current folder row
        │               ├── Albums heading, album rows, New album row
        │               └── Tags heading and tag rows
        └── adw::NavigationPage "<active source name>"
            └── adw::ToolbarView
                ├── top: adw::HeaderBar → Open Folder icon button
                ├── top: gtk::Box.library-controls
                │   ├── gtk::DropDown → All, Photos, Videos
                │   ├── gtk::Button → Item actions
                │   ├── expanding spacer
                │   └── view-grid-symbolic icon + gtk::Scale → Thumbnail size
                └── content: gtk::Stack (no transition, nonhomogeneous)
                    ├── "grid": gtk::ScrolledWindow
                    │   └── gtk::GridView.media-grid
                    │       └── native child node
                    │           └── gtk::Box.media-tile (vertical, centered)
                    │               ├── gtk::Overlay.media-frame
                    │               │   ├── measured child: empty gtk::Box
                    │               │   ├── overlay: centered placeholder gtk::Image
                    │               │   ├── overlay: thumbnail gtk::Picture
                    │               │   ├── overlay: preview gtk::Picture
                    │               │   └── overlay: gtk::Box.video-badge
                    │               │       └── play gtk::Image + duration gtk::Label
                    │               └── gtk::Label.media-caption
                    └── "status": adw::StatusPage
```

Use one content header title derived from the navigation page title. Folder shows its basename (fall back to its displayed path), and album and tag show their exact names. Use the full folder path as the sidebar row tooltip. Section headings are nonselectable and nonfocusable. The New album popover opens from its button under the album rows, including when there are zero albums.

### Empty and error states

Determine the status after loading the active source and applying the selected filter. Switch the existing stack page and update the same status widget. Keep the header and control bar visible.

| Condition | Title | Description | Action |
| --- | --- | --- | --- |
| No paths from the folder scan | No media to show | Choose a folder containing photos or videos. | Open Folder |
| Empty album | This album is empty | Select an item and choose Add to album from its menu. | |
| Empty tag | No items with this tag | Select an item and choose Add tag from its menu. | |
| Source has items and the filter removes all of them | No photos to show / No videos to show | Switch to All to see every item in this source. | Show All |
| Album/tag item query fails | Could not load this collection | Try loading the collection again. | Retry |

Use a source icon (folder, photo album, or tag) for an empty source, a media icon for a filtered view, and a warning icon for a query failure. Reuse the header folder action, the dropdown setter, and the refresh callback for the corresponding status buttons. Folder scan results can include an empty return for an unreadable or missing folder under the current scan API, so the folder copy makes no claim about what is on disk.

## Grid behavior

- Use `gtk::GridView` with `gtk::StringList`, `gtk::SingleSelection`, and a `gtk::SignalListItemFactory`. Turn off auto-selection and allow unselect. Use vertical reflow with 1–16 columns and a direct scrolled parent (horizontal policy Never, vertical Automatic). Use a 12 px outer inset and a minimum 12 px gap, with surplus width distributed by GridView around centered tiles.
- Use three thumbnail sizes in logical pixels (128, 160, 224), defaulting to 160. Use a `gtk::Scale` with an integer 0–2 range, step/page increment 1, and a formatter that shows “Small”, “Medium”, or “Large”. Place the value to the right of the scale and set its accessible label to “Thumbnail size”. Swap the `zoom-small` / `zoom-large` GridView classes on value change, removing both for Medium. The layout reflows without a model splice, rescan, or thumbnail regeneration.
- Set the square size through the frame CSS, with the tile centered in its grid cell. Leave the pictures and badges unmeasured so intrinsic image sizes and video aspect ratios never set the grid geometry. Both pictures fill the overlay, use `gtk::ContentFit::Cover`, and have `can_shrink=true`. Set the frame overflow to Hidden so the images are clipped to the CSS radius. Set the overlay decorations to `can_target=false`. Show a centered generic photo/video icon until a thumbnail arrives and keep it on failure.
- Show a single, end-ellipsized filename below the frame, with the full name as a tooltip. Set caption width and max-width in characters to 1 so the square determines tile width. Assign the accessible list item label in bind using the full filename plus “Photo” or “Video”, and clear it in unbind. Icon-only controls have explicit accessible labels and tooltips. The badge and thumbnail paintables are decorative descendants of the named item.
- Show a lower-end play glyph (`media-playback-start-symbolic`, 14 px) on all videos from first paint. Append the duration once the preview discovers it. Read `GtkMediaStream:duration` in microseconds on preparation/duration notifications and cache positive values for the current listing by path. Use `m:ss` below one hour and `h:mm:ss` above it. Keep the glyph when duration is unknown. Clear the cache when the listing is replaced. This uses the preview decoder and avoids per-tile media probes.
- Start muted hover playback after 150 ms on the video frame, with one live preview stream for the entire grid. Use a `gtk::MediaFile` as the preview picture's paintable. Realize the stream against the tile’s native surface before loading the file and pair it with unrealize during cleanup. Mute before play. Keep the thumbnail underneath and reveal the preview only when the stream reports that it is prepared and has video. Stop and release it on pointer leave, playback end or error, list item unbind, or grid unmap. Cancel pending hover work at the same points. Skip autoplay when GTK animations are disabled. Hover never changes selection or focus.
- Use native GridView selection and arrow-key movement. Single click selects and double-click or Enter activates via `GridView::activate`. Secondary click selects the bound item and opens its menu. The grid handles Menu / Shift+F10 for the selection through the same stable Item actions button used by Tab and Enter. Use an accent ring and tinted background for selection, and a separate outline for keyboard focus. Keep default focus behavior elsewhere.

## Exact stylesheet

Add `src/style.css` during implementation. Sidebar and standard controls use Adwaita styling. Theme tokens support light, dark, and high-contrast appearances. The fixed black scrim and white glyph keep the video badge legible over arbitrary media.

```css
.library-controls {
  padding: 6px 12px;
  border-bottom: 1px solid alpha(@window_fg_color, 0.12);
}

gridview.media-grid {
  padding: 10px;
  border-spacing: 8px;
  background-color: @view_bg_color;
  color: @view_fg_color;
}

gridview.media-grid > child {
  padding: 2px;
  border-radius: 12px;
  background-color: transparent;
  color: @view_fg_color;
}

gridview.media-grid > child:hover {
  background-color: alpha(@view_fg_color, 0.08);
}

gridview.media-grid > child:selected {
  background-color: alpha(@accent_bg_color, 0.20);
}

gridview.media-grid > child:focus-visible {
  outline: 2px solid @view_fg_color;
  outline-offset: -2px;
}

.media-frame {
  min-width: 160px;
  min-height: 160px;
  border-radius: 10px;
  background-color: alpha(@view_fg_color, 0.10);
}

.media-grid.zoom-small .media-frame {
  min-width: 128px;
  min-height: 128px;
}

.media-grid.zoom-large .media-frame {
  min-width: 224px;
  min-height: 224px;
}

gridview.media-grid > child:selected .media-frame {
  box-shadow: 0 0 0 2px @accent_color;
}

.media-caption {
  padding: 4px 2px 0;
  font-size: 0.90em;
}

.video-badge {
  margin: 6px;
  padding: 3px 6px;
  border-radius: 6px;
  background-color: rgba(0, 0, 0, 0.84);
  color: white;
  font-size: 0.85em;
  font-weight: bold;
}
```

The controls box uses 8 px widget spacing and the scale requests 112 px of width. The badge uses 4 px widget spacing, `halign=End` and `valign=End`. Set the caption xalign to 0.0 and use plain text for filesystem and database names.

## Dependency and file changes

Add only libadwaita. Its 0.7 bindings use gtk4-rs 0.9; Ubuntu 24.04 provides libadwaita 1.5 and GTK 4.14. Enable `v4_12` on the existing GTK dependency for list item accessibility and the string CSS loader. Keep rusqlite as configured.

```toml
gtk = { package = "gtk4", version = "0.9", features = ["v4_12"] }
adw = { package = "libadwaita", version = "0.7", features = ["v1_5"] }
```

Install `libadwaita-1-dev` beside the existing GTK development package when building on Ubuntu. Use the existing GTK media backend for playback. The split view generates compact Back navigation, and libadwaita supplies coordinated headers, status pages, toasts, and desktop appearance so the app can delegate those behaviors to the toolkit.

### `src/main.rs`

1. Create an `adw::Application` and `adw::ApplicationWindow`, using `set_content` for the widget tree. Keep the app ID and folder startup logic. Use the default `AdwStyleManager` color scheme. In application startup, load `provider.load_from_string(include_str!("style.css"))` into a `gtk::CssProvider` and register it for the default display at `gtk::STYLE_PROVIDER_PRIORITY_APPLICATION`.
2. Build the navigation split view and two toolbar/header pairs. Add a window breakpoint from `max-width: 680sp` with a setter for the split view's `collapsed` property. Set `show_content=true` initially. Use row selection to update the source. Use sidebar row activation to show content in compact mode even when the row is already selected. Programmatic row restoration during a rebuild must leave the navigation page alone.
3. Reuse the folder picker for the header and status page. Keep the current filter across source changes. Update the source title and stack in refresh; branch on album/tag database results before filtering. Clear selection on a model replacement so the action button never redirects an old index to a new file. If a successful sidebar rebuild confirms the active tag disappeared after the final item was trashed, select the current folder and refresh that source.
4. Move the retained New album row to the Albums section by passing its row explicitly to the sidebar rebuild. Keep the Tags heading below it. Hook the selected-item notification to the action button sensitivity. When the action button is invoked, get the current selected item from the returned selection model and pass its path to the shared menu callback. Attach a key controller to the returned GridView to invoke the same button for Menu and Shift+F10 when there is a selection.
5. Pass the existing refresh callback and a feedback callback to `ops`. Feedback adds a plain-text toast to the window overlay; capture the overlay weakly. Arranging callbacks should preserve the initial refresh slot pattern without a widget/closure reference cycle.

### `src/grid.rs`

1. Complete this wiring against the in-progress grid and thumbnail work. Expose the scrolled widget, underlying GridView, StringList, and SingleSelection from `grid::build` (a small named return struct). Accept the shared item-menu callback. Main owns the zoom scale and toggles classes on the returned GridView. Extend `MenuFn` to return `Option<gtk::Popover>` so a recycled tile can close a menu it opened.
2. In factory setup, create the tile widgets and controllers once. Bind the path, accessible label, thumbnail request, and badge. Keep per-realized-tile state for the currently bound path and a generation token. Async thumbnail/preview callbacks check the token and current path through weak references before applying results. Unbind must close any tile popover, invalidate callbacks, clear images and labels, and release the preview. Connecting or disconnecting a signal must follow the signal owner's lifetime.
3. Use GridView activation for file opening. Resolve the current list item position and path at secondary-click time. Reuse the cache and request interface in `thumb.rs` as supplied by the thumbnail implementation.

### `src/ops.rs`

1. Keep `show_menu` as the common entry point and return its popover after opening it. Preserve it as an anchored, keyboard-operable popover for the existing Rename, Move to…, Move to Trash, Add to album…, and Add tag… flows. Keep one open menu at a time and close it before model replacement. Unparent on close; resolve the host window before closing the popover when launching a dialog.
2. On Move to Trash, present an `AdwAlertDialog` with the filename, a note that album and tag links will be removed, and Cancel / Move to Trash. Cancel is the default and close response. Style the trash response as destructive. On confirmation, use the existing `gio::File::trash` and `Db::forget_path`. Refresh after the filesystem change. Show “Moved to Trash” only if both steps succeed; show “Moved to Trash, but links could not be removed” on partial success.
3. Turn action failures into brief feedback toasts and keep detailed stderr messages. Keep rename/move membership updates and the current dialogs/entry flows. Treat dismissed folder selection as cancellation.

### `src/style.css`

Copy the stylesheet above. CSS classes match the widget tree. No schema or scan changes are required.

## Design evidence

- GNOME Photos used an image-first grid and context-specific empty states. Loupe makes opening an image obvious. That informed the square grid and the Open Folder action in the empty folder state. [GNOME Photos grid design](https://blogs.gnome.org/aday/2015/07/01/photos-future-plans/) · [GNOME Photos empty states](https://bugzilla.gnome.org/show_bug.cgi?id=725623) · [Loupe opening guide](https://help.gnome.org/loupe/opening-images.html)
- Shotwell's sidebar and size slider make collections easy to browse. digiKam puts useful metadata under each thumbnail. Apple Photos offers a scalable square grid and keyboard selection. For a filesystem manager, a single filename caption keeps rename and move targets identifiable. [Shotwell photo views](https://shotwell-project.org/doc/html/view-view.html) · [digiKam Icon View](https://docs.digikam.org/en/main_window/image_view.html) · [Apple Photos grid](https://support.apple.com/guide/photos/browse-your-photo-library-pht53854a251/mac) · [Apple Photos keyboard selection](https://support.apple.com/guide/photos/pht40b0be510/mac)
- Google Photos separates selection from opening, offers control over automatic grid playback, and exposes Undo after trash. Here, a persistent video badge and a muted pointer preview make each video identifiable before playback begins. GIO Trash returns success or failure, and this app drops memberships after trash. Restoring the exact file and its membership would require additional bookkeeping. [Google Photos selection](https://support.google.com/photos/answer/6220402?co=GENIE.Platform%3DDesktop) · [Playback accessibility](https://support.google.com/photos/answer/6191058) · [Trash and restore](https://support.google.com/photos/answer/6128858?co=GENIE.Platform%3DDesktop) · [GIO Trash API](https://docs.gtk.org/gio/method.File.trash.html)
- GTK's grid, factory lifecycle, content fit, and native keyboard behavior support a virtualized grid without a custom layout widget. Use the Adwaita 1.5 named colors and GTK 4.14 CSS. [GTK GridView](https://docs.gtk.org/gtk4/class.GridView.html) · [GTK 4.14 grid spacing](https://raw.githubusercontent.com/GNOME/gtk/4.14.5/gtk/gtkgridview.c#L687-L721) · [GTK media preview lifecycle](https://raw.githubusercontent.com/GNOME/gtk/4.14.5/gtk/gtkvideo.c#L654-L715) · [Factory lifecycle](https://gtk-rs.org/gtk4-rs/stable/0.9/docs/gtk4/struct.SignalListItemFactory.html) · [GNOME keyboard HIG](https://developer.gnome.org/hig/guidelines/keyboard.html) · [Adwaita 1.5 color definitions](https://github.com/GNOME/libadwaita/blob/1.5.0/src/stylesheet/_defaults.scss)
- GNOME's sidebar, placeholder, destructive dialog and toast patterns fit the shell and feedback above. The published crate manifest and Ubuntu package versions support the dependency pin. [Sidebar HIG](https://developer.gnome.org/hig/patterns/nav/sidebars.html) · [Navigation split view](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/1.5/class.NavigationSplitView.html) · [Placeholder HIG](https://developer.gnome.org/hig/patterns/feedback/placeholders.html) · [Dialog HIG](https://developer.gnome.org/hig/patterns/feedback/dialogs.html) · [Toast HIG](https://developer.gnome.org/hig/patterns/feedback/toasts.html) · [Rust bindings manifest](https://docs.rs/crate/libadwaita/0.7.2/source/Cargo.toml.orig) · [Ubuntu Noble libadwaita](https://packages.ubuntu.com/en/noble/libadwaita-1-dev) · [Ubuntu Noble GTK](https://packages.ubuntu.com/en/noble-updates/libgtk-4-dev)

## Implementation check

During implementation on Ubuntu 24.04, run `cargo build` and `cargo test`. In a folder with photos and videos, verify resizing through 680sp, Back and reactivation of the current row, all filter and empty states, zoom without selection resets, keyboard activation and item actions, and light/dark/high-contrast rendering. Rapidly hover, scroll, zoom, and change source to check for stale thumbnails, audio, and leftover menus. Use a disposable album/tagged file to verify Trash cancellation, membership cleanup on confirmation, feedback, and the last-item tag fallback.

## Out of scope

- In-app Trash undo, bulk selection and batch file operations.
- Built-in photo viewer, editing, and a full video player.
- Collection-wide duration probing, scan redesign, and new persistent preferences.

## Decision summary

Use one adaptive Library sidebar with Folder, Albums, and Tags.  
Keep the All / Photos / Videos filter above a virtualized, zoomable square grid.  
Show filename captions and persistent play badges with duration when available.  
Reuse single-item actions, with Trash confirmation and a result toast.  
Add libadwaita 0.7 and load one GTK stylesheet.
