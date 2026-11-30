# ReviewDB

Requires a Workshop Client build with profile tab support.

ReviewDB adds a Reviews tab to profiles in Workshop Client. The tab displays community reviews, with controls for posting, voting, reporting, and blocking. Those actions require a ReviewDB account. The plugin connects to the ReviewDB service to load and manage reviews.

On desktop, open **Workshop Settings → Plugins List → ReviewDB → Settings** and choose **Log in with Discord** to open Discord’s consent dialog. If you already have a ReviewDB-issued token, choose **Use a token**. Workshop verifies that the ReviewDB session belongs to your active Discord account before saving it.

On Android, open **Reviews** on a profile to read reviews. Tapping a vote while signed out opens Discord’s consent screen. After signing in, tap the vote again.

Build Workshop Client from the repository root to compile and bundle the plugin. See the [main README](../../README.md) for setup.
