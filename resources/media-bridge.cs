// Music Overlayer media bridge, as a small program (media-bridge.exe).
//
// The same bridge as media-bridge.ps1, without PowerShell: about 15 MB of memory where Windows
// PowerShell takes about 90. Built with media-native.cs by scripts/build-bridge.mjs, with the C#
// compiler that comes with Windows (.NET Framework 4.x), so it must stay C# 5: no string
// interpolation, no ?. and no expression-bodied members. That compiler can't see the WinRT types
// without the Windows SDK, so they're found when it runs and used through reflection, the way
// PowerShell does it.
//
// Messages (stdout, one JSON object per line) and commands (stdin, one per line) are the ones
// documented at the top of media-bridge.ps1. "hello" says {"t":"hello","bridge":"exe",...}.
// Run it with -Diagnose to print what it can read, then exit.

using System;
using System.Collections;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;

namespace MusicOverlayer
{
    /// <summary>A JSON object written in the order its fields are added.</summary>
    internal sealed class JsonObject
    {
        private readonly StringBuilder text = new StringBuilder("{");
        private bool first = true;

        private JsonObject Key(string name)
        {
            if (!first) text.Append(',');
            first = false;
            text.Append(Json.Quote(name)).Append(':');
            return this;
        }

        public JsonObject Raw(string name, string json) { Key(name).text.Append(json); return this; }
        public JsonObject Str(string name, string value) { return Raw(name, value == null ? "null" : Json.Quote(value)); }
        public JsonObject Num(string name, long value) { return Raw(name, value.ToString(CultureInfo.InvariantCulture)); }
        public JsonObject Num(string name, double? value) { return Raw(name, Json.Number(value)); }
        public JsonObject Bool(string name, bool? value) { return Raw(name, value.HasValue ? (value.Value ? "true" : "false") : "null"); }
        public JsonObject Null(string name) { return Raw(name, "null"); }

        public override string ToString() { return text.ToString() + "}"; }
    }

    internal static class Json
    {
        public static string Quote(string value)
        {
            if (value == null) return "null";
            var builder = new StringBuilder(value.Length + 2);
            builder.Append('"');
            foreach (char c in value)
            {
                switch (c)
                {
                    case '"': builder.Append("\\\""); break;
                    case '\\': builder.Append("\\\\"); break;
                    case '\n': builder.Append("\\n"); break;
                    case '\r': builder.Append("\\r"); break;
                    case '\t': builder.Append("\\t"); break;
                    case '\b': builder.Append("\\b"); break;
                    case '\f': builder.Append("\\f"); break;
                    default:
                        if (c < 0x20 || c == (char)0x2028 || c == (char)0x2029) builder.Append("\\u").Append(((int)c).ToString("x4"));
                        else builder.Append(c);
                        break;
                }
            }
            builder.Append('"');
            return builder.ToString();
        }

        public static string Number(double? value)
        {
            if (!value.HasValue || double.IsNaN(value.Value) || double.IsInfinity(value.Value)) return "null";
            return value.Value.ToString("R", CultureInfo.InvariantCulture);
        }

        public static string Array(IEnumerable<string> values)
        {
            var builder = new StringBuilder("[");
            bool first = true;
            foreach (string value in values)
            {
                if (!first) builder.Append(',');
                first = false;
                builder.Append(Quote(value));
            }
            return builder.Append(']').ToString();
        }
    }

    /// <summary>The WinRT types and calls the bridge uses, found when it runs.</summary>
    internal static class WinRT
    {
        public static Type Manager, Session, Properties, RepeatMode, StreamReference, StreamWithContentType, RandomAccessStream, InputStream;
        private static MethodInfo asTaskGeneric;
        private static MethodInfo asStreamForRead;
        private static readonly Dictionary<Type, MethodInfo> asTask = new Dictionary<Type, MethodInfo>();

        private static Type Find(string name, string assembly)
        {
            return Type.GetType(name + ", " + assembly + ", ContentType=WindowsRuntime", true);
        }

        public static void Load()
        {
            Manager = Find("Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager", "Windows.Media.Control");
            Session = Find("Windows.Media.Control.GlobalSystemMediaTransportControlsSession", "Windows.Media.Control");
            Properties = Find("Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties", "Windows.Media.Control");
            RepeatMode = Find("Windows.Media.MediaPlaybackAutoRepeatMode", "Windows.Media");
            StreamReference = Find("Windows.Storage.Streams.IRandomAccessStreamReference", "Windows.Storage.Streams");
            StreamWithContentType = Find("Windows.Storage.Streams.IRandomAccessStreamWithContentType", "Windows.Storage.Streams");
            RandomAccessStream = Find("Windows.Storage.Streams.IRandomAccessStream", "Windows.Storage.Streams");
            InputStream = Find("Windows.Storage.Streams.IInputStream", "Windows.Storage.Streams");

            Assembly runtime = Assembly.Load("System.Runtime.WindowsRuntime, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b77a5c561934e089");
            foreach (MethodInfo method in runtime.GetType("System.WindowsRuntimeSystemExtensions", true).GetMethods())
            {
                if (method.Name != "AsTask" || !method.IsGenericMethodDefinition) continue;
                ParameterInfo[] parameters = method.GetParameters();
                if (parameters.Length == 1 && parameters[0].ParameterType.Name == "IAsyncOperation`1") { asTaskGeneric = method; break; }
            }
            if (asTaskGeneric == null) throw new InvalidOperationException("Couldn't find WindowsRuntimeSystemExtensions.AsTask.");
            asStreamForRead = runtime.GetType("System.IO.WindowsRuntimeStreamExtensions", true).GetMethod("AsStreamForRead", new[] { InputStream });
        }

        /// <summary>Waits for a WinRT IAsyncOperation&lt;resultType&gt;.</summary>
        public static object Wait(object operation, Type resultType, int timeoutMs)
        {
            MethodInfo method;
            if (!asTask.TryGetValue(resultType, out method))
            {
                method = asTaskGeneric.MakeGenericMethod(resultType);
                asTask[resultType] = method;
            }
            var task = (Task)Invoke(method, null, operation);
            if (!task.Wait(timeoutMs)) throw new TimeoutException("Windows didn't answer in time (" + resultType.FullName + ").");
            return task.GetType().GetProperty("Result").GetValue(task, null);
        }

        public static object Invoke(MethodInfo method, object target, params object[] args)
        {
            try { return method.Invoke(target, args); }
            catch (TargetInvocationException error) { throw Unwrap(error); }
        }

        /// <summary>Calls a method found on a type (a runtime class, or a WinRT interface the object has).</summary>
        public static object Call(Type type, object target, string name, params object[] args)
        {
            var types = new Type[args.Length];
            for (int i = 0; i < args.Length; i++) types[i] = args[i].GetType();
            MethodInfo method = type.GetMethod(name, types);
            if (method == null) throw new MissingMethodException(type.Name, name);
            return Invoke(method, target, args);
        }

        public static object Get(object target, string name)
        {
            PropertyInfo property = target.GetType().GetProperty(name);
            if (property == null) throw new MissingMemberException(target.GetType().Name, name);
            try { return property.GetValue(target, null); }
            catch (TargetInvocationException error) { throw Unwrap(error); }
        }

        public static Stream AsStreamForRead(object stream)
        {
            return (Stream)Invoke(asStreamForRead, null, stream);
        }

        public static Exception Unwrap(Exception error)
        {
            while (true)
            {
                var aggregate = error as AggregateException;
                if (aggregate != null && aggregate.InnerExceptions.Count == 1) { error = aggregate.InnerExceptions[0]; continue; }
                if (error is TargetInvocationException && error.InnerException != null) { error = error.InnerException; continue; }
                return error;
            }
        }
    }

    internal sealed class Artwork
    {
        public string Mime, Base64, Why;
        public int Length;
    }

    internal sealed class SessionState
    {
        public string Json, Key, Title;
        public int Status;
        public object Properties;
        // For the diagnostics.
        public string Artist, Album;
        public long Position, Start, End;
        public int Controls;
        public bool? Shuffle;
        public int? Repeat;
    }

    public static class Bridge
    {
        private static StreamWriter writer;
        private static readonly object writeLock = new object();
        private static readonly CultureInfo invariant = CultureInfo.InvariantCulture;

        private static int pollMs = 500, idlePollMs = 1500;
        private static bool diagnose;

        private static void Send(string line)
        {
            lock (writeLock) writer.WriteLine(line);
        }

        private static void Send(JsonObject message) { Send(message.ToString()); }

        private static JsonObject Message(string type) { return new JsonObject().Str("t", type); }

        private static string lastError = "";
        private static DateTime lastErrorAt = DateTime.MinValue;
        private static void SendError(string text)
        {
            DateTime now = DateTime.UtcNow;
            if (text != lastError || (now - lastErrorAt).TotalSeconds > 15)
            {
                lastError = text;
                lastErrorAt = now;
                Send(Message("error").Str("message", text));
            }
        }

        private static string Why(Exception error) { return WinRT.Unwrap(error).Message; }

        private static DateTime lastUsageAt = DateTime.MinValue;
        private static void SendUsage()
        {
            lastUsageAt = DateTime.UtcNow;
            try
            {
                Process self = Process.GetCurrentProcess();
                Send(Message("usage").Num("cpuMs", (long)self.TotalProcessorTime.TotalMilliseconds).Num("memKb", self.PrivateMemorySize64 / 1024));
            }
            catch (Exception) { Send(Message("usage")); }
        }

        private static string FromBase64(string encoded)
        {
            return Encoding.UTF8.GetString(Convert.FromBase64String(encoded));
        }

        // --- Native helper (media-native.cs, built into this program) ----------------------------------

        private static bool native;
        private static string nativeError = "";

        private static void InitializeNative()
        {
            // Built into this program, so it's always there; a COM problem shows on each call instead
            // (and is reported there), as it did in the PowerShell bridge.
            native = true;
        }

        // --- Sessions ----------------------------------------------------------------------------------

        private static object manager;
        private static object selected;          // session currently shown in the widget
        private static string shownId;           // its app id
        private static object shownSession;      // the session shown last (kept while a browser is between songs)
        private static string shownTitle = "";   // its title: tabs of one browser share an app id
        private static int shownStatus = -1;     // its playback status (4 = playing)
        private static string pinnedId;          // app id picked by hand with "cycle"
        private static DateTime pinnedAt = DateTime.MinValue;
        private static string allowPattern = "", blockPattern = "";
        private static string lastStateJson = "", lastAppsJson = "";
        private static readonly Dictionary<string, DateTime> startedAt = new Dictionary<string, DateTime>();
        private static readonly Dictionary<string, DateTime> lastPlayed = new Dictionary<string, DateTime>();
        private static HashSet<string> wasPlaying = new HashSet<string>();
        private static bool holding;
        // Browsers pause or drop their media session for a moment between songs. A player that was
        // just playing keeps being shown for this long while its session is gone.
        private const int HoldMs = 15000;

        private static void SetFilter(string encoded)
        {
            if (string.IsNullOrEmpty(encoded)) return;
            try
            {
                var serializer = new System.Web.Script.Serialization.JavaScriptSerializer();
                var spec = serializer.Deserialize<Dictionary<string, object>>(FromBase64(encoded));
                object allow, block;
                allowPattern = spec != null && spec.TryGetValue("allow", out allow) && allow != null ? allow.ToString() : "";
                blockPattern = spec != null && spec.TryGetValue("block", out block) && block != null ? block.ToString() : "";
                pinnedId = null;
                lastStateJson = "";
            }
            catch (Exception error)
            {
                SendError("Ignored an invalid player filter: " + Why(error));
            }
        }

        private static bool Allowed(string appId)
        {
            try
            {
                if (blockPattern.Length > 0 && Regex.IsMatch(appId, blockPattern, RegexOptions.IgnoreCase)) return false;
                if (allowPattern.Length == 0) return true;
                return Regex.IsMatch(appId, allowPattern, RegexOptions.IgnoreCase);
            }
            catch (Exception)
            {
                return true;
            }
        }

        private static void ConnectManager()
        {
            object operation = WinRT.Invoke(WinRT.Manager.GetMethod("RequestAsync"), null);
            manager = WinRT.Wait(operation, WinRT.Manager, 8000);
            if (!diagnose) Send(Message("ready"));
        }

        private static string AppId(object session)
        {
            try { return Convert.ToString(WinRT.Get(session, "SourceAppUserModelId")) ?? ""; }
            catch (Exception) { return ""; }
        }

        private static object PlaybackInfo(object session)
        {
            return WinRT.Call(WinRT.Session, session, "GetPlaybackInfo");
        }

        private static int Status(object session)
        {
            try { return Convert.ToInt32(WinRT.Get(PlaybackInfo(session), "PlaybackStatus"), invariant); }
            catch (Exception) { return -1; }
        }

        private static object CurrentSession()
        {
            return WinRT.Call(WinRT.Manager, manager, "GetCurrentSession");
        }

        private static void PublishApps(List<object> all)
        {
            var ids = new List<string>();
            foreach (object session in all)
            {
                string id = AppId(session);
                if (id.Length > 0 && !ids.Contains(id)) ids.Add(id);
            }
            string json = Message("apps").Raw("ids", Json.Array(ids)).ToString();
            if (json != lastAppsJson)
            {
                Send(json);
                lastAppsJson = json;
            }
        }

        private static List<object> EverySession()
        {
            var all = new List<object>();
            try
            {
                foreach (object session in (IEnumerable)WinRT.Call(WinRT.Manager, manager, "GetSessions"))
                {
                    if (session != null) all.Add(session);
                }
            }
            catch (Exception)
            {
                object current = CurrentSession();
                if (current != null) all.Add(current);
            }
            return all;
        }

        // Sessions of the apps the widget is allowed to show (music players, browsers).
        private static List<object> AllSessions()
        {
            List<object> all = EverySession();
            PublishApps(all);
            return all.FindAll(session => Allowed(AppId(session)));
        }

        private static object FindSession(List<object> list, string appId)
        {
            if (string.IsNullOrEmpty(appId)) return null;
            return list.Find(session => AppId(session) == appId);
        }

        private static object ReadProperties(object session, int timeoutMs)
        {
            return WinRT.Wait(WinRT.Call(WinRT.Session, session, "TryGetMediaPropertiesAsync"), WinRT.Properties, timeoutMs);
        }

        private static string Title(object session)
        {
            try
            {
                object properties = ReadProperties(session, 1500);
                if (properties != null) return Convert.ToString(WinRT.Get(properties, "Title")) ?? "";
            }
            catch (Exception) { }
            return "";
        }

        // The shown session in the list. Tabs of one browser share an app id (two Opera tabs are both
        // "Opera"), so it's the same session object if Windows hands that back, else the one of the
        // same app with the same title. Strict: a lone session of that app with another title counts as
        // another tab, not as the shown one.
        private static object FindShown(List<object> list, bool strict)
        {
            if (string.IsNullOrEmpty(shownId)) return null;
            List<object> same = list.FindAll(session => AppId(session) == shownId);
            if (same.Count == 0) return null;
            foreach (object session in same)
            {
                if (ReferenceEquals(session, shownSession)) return session;
            }
            if (same.Count == 1 && !strict) return same[0];
            foreach (object session in same)
            {
                if (Title(session) == shownTitle) return session;
            }
            return strict ? null : same[0];
        }

        private static DateTime TimeOf(Dictionary<string, DateTime> map, string appId)
        {
            DateTime at;
            if (!string.IsNullOrEmpty(appId) && map.TryGetValue(appId, out at)) return at;
            return DateTime.MinValue;
        }

        // The playing session whose player started most recently after since, other than exceptId.
        private static object StartedAfter(List<object> playing, DateTime since, string exceptId)
        {
            object best = null;
            DateTime bestAt = since;
            foreach (object session in playing)
            {
                string id = AppId(session);
                if (id == exceptId) continue;
                DateTime at = TimeOf(startedAt, id);
                if (at > bestAt)
                {
                    best = session;
                    bestAt = at;
                }
            }
            return best;
        }

        // Which player to show. The shown player stays until a different player is started after it
        // stopped (or after it was picked by hand). Another app that was already playing doesn't take
        // over: Spotify can report "playing" while it plays on another device, and a browser pauses or
        // drops its session between two songs. With nothing shown, show what plays, preferring the
        // player Windows considers current.
        private static object SelectSession(List<object> list)
        {
            DateTime now = DateTime.UtcNow;
            holding = false;

            var playing = new List<object>();
            var nowPlaying = new HashSet<string>();
            foreach (object session in list)
            {
                if (Status(session) != 4) continue;
                string id = AppId(session);
                playing.Add(session);
                nowPlaying.Add(id);
                if (!wasPlaying.Contains(id)) startedAt[id] = now;
                lastPlayed[id] = now;
            }
            wasPlaying = nowPlaying;

            if (!string.IsNullOrEmpty(shownId))
            {
                object shown = FindShown(list, true);
                if (shown != null && Status(shown) == 4)
                {
                    // Picked by hand and now playing: the usual rules apply again.
                    if (shownId == pinnedId) pinnedId = null;
                    return shown;
                }
                DateTime playedAt = TimeOf(lastPlayed, shownId);
                // A second of slack: a player started just before this one was paused still counts.
                DateTime since = playedAt > DateTime.MinValue ? playedAt.AddSeconds(-1) : playedAt;
                if (shownId == pinnedId && pinnedAt > since) since = pinnedAt;
                object started = StartedAfter(playing, since, shownId);
                if (started != null) return started;
                // Another tab of the same browser plays: show that tab, unless this one was picked by hand.
                if (nowPlaying.Contains(shownId) && shownId != pinnedId)
                {
                    foreach (object session in playing)
                    {
                        if (AppId(session) == shownId && !ReferenceEquals(session, shown)) return session;
                    }
                }
                if (shown != null) return shown;
                // Gone right after playing: most likely between two songs.
                if (Allowed(shownId) && (now - playedAt).TotalMilliseconds <= HoldMs)
                {
                    holding = true;
                    return null;
                }
            }

            if (list.Count == 0) return null;

            string currentId = null;
            try
            {
                object current = CurrentSession();
                if (current != null) currentId = AppId(current);
            }
            catch (Exception) { }

            if (playing.Count > 0)
            {
                object match = FindSession(playing, currentId);
                if (match != null) return match;
                match = StartedAfter(playing, DateTime.MinValue, "");
                if (match != null) return match;
                return playing[0];
            }

            // Nothing plays: the player that played last, else the one Windows considers current.
            object best = null;
            DateTime bestAt = DateTime.MinValue;
            foreach (object session in list)
            {
                DateTime at = TimeOf(lastPlayed, AppId(session));
                if (at > bestAt)
                {
                    best = session;
                    bestAt = at;
                }
            }
            if (best != null) return best;
            object currentMatch = FindSession(list, currentId);
            return currentMatch ?? list[0];
        }

        // Shows the next session (by hand). Goes session by session, so two tabs of one browser can be
        // picked too.
        private static void SwitchSession()
        {
            List<object> list = AllSessions();
            if (list.Count < 2) return;
            var titles = list.ConvertAll(session => Title(session));
            int index = -1;
            for (int i = 0; i < list.Count && index < 0; i++)
            {
                if (AppId(list[i]) == shownId && titles[i] == shownTitle) index = i;
            }
            for (int i = 0; i < list.Count && index < 0; i++)
            {
                if (AppId(list[i]) == shownId) index = i;
            }
            int nextIndex = (index + 1) % list.Count;
            object next = list[nextIndex];
            shownId = AppId(next);
            shownSession = next;
            shownTitle = titles[nextIndex];
            pinnedId = shownId;
            pinnedAt = DateTime.UtcNow;
            lastStateJson = "";
        }

        private static long Milliseconds(object timeSpan)
        {
            try { return (long)Math.Round(((TimeSpan)timeSpan).TotalMilliseconds); }
            catch (Exception) { return 0; }
        }

        private static bool Flag(object controls, string name)
        {
            try { return Convert.ToBoolean(WinRT.Get(controls, name), invariant); }
            catch (Exception) { return false; }
        }

        private static int Controls(object info)
        {
            object controls = WinRT.Get(info, "Controls");
            int mask = 0;
            if (Flag(controls, "IsPlayEnabled")) mask |= 1;
            if (Flag(controls, "IsPauseEnabled")) mask |= 2;
            if (Flag(controls, "IsNextEnabled")) mask |= 4;
            if (Flag(controls, "IsPreviousEnabled")) mask |= 8;
            if (Flag(controls, "IsPlaybackPositionEnabled")) mask |= 16;
            if (Flag(controls, "IsShuffleEnabled")) mask |= 32;
            if (Flag(controls, "IsRepeatEnabled")) mask |= 64;
            if (Flag(controls, "IsPlayPauseToggleEnabled")) mask |= 128;
            return mask;
        }

        // The volume-mixer level of the app behind a session, or null.
        private static AppVolume AppVolumeOf(string appId)
        {
            if (!native || string.IsNullOrEmpty(appId)) return null;
            try
            {
                AppVolume volume = AudioApps.Get(appId);
                if (volume.Found) return volume;
            }
            catch (Exception error)
            {
                SendError("Couldn't read the player's volume: " + Why(error));
            }
            return null;
        }

        private static string Text(object properties, string name)
        {
            if (properties == null) return "";
            try { return Convert.ToString(WinRT.Get(properties, name)) ?? ""; }
            catch (Exception) { return ""; }
        }

        private static SessionState ReadSessionState(object session)
        {
            object info = PlaybackInfo(session);
            object timeline = WinRT.Call(WinRT.Session, session, "GetTimelineProperties");

            object properties = null;
            try { properties = ReadProperties(session, 2500); }
            catch (Exception error) { SendError("Couldn't read track details: " + Why(error)); }

            object shuffleValue = WinRT.Get(info, "IsShuffleActive");
            bool? shuffle = shuffleValue == null ? (bool?)null : Convert.ToBoolean(shuffleValue, invariant);
            object repeatValue = WinRT.Get(info, "AutoRepeatMode");
            int? repeat = repeatValue == null ? (int?)null : Convert.ToInt32(repeatValue, invariant);
            object rateValue = WinRT.Get(info, "PlaybackRate");
            double rate = rateValue == null ? 1.0 : Convert.ToDouble(rateValue, invariant);

            long updated = 0;
            try { updated = ((DateTimeOffset)WinRT.Get(timeline, "LastUpdatedTime")).ToUnixTimeMilliseconds(); }
            catch (Exception) { }
            long position = Milliseconds(WinRT.Get(timeline, "Position"));
            long start = Milliseconds(WinRT.Get(timeline, "StartTime"));
            long end = Milliseconds(WinRT.Get(timeline, "EndTime"));

            string app = AppId(session);
            string title = Text(properties, "Title");
            string artist = Text(properties, "Artist");
            string album = Text(properties, "AlbumTitle");
            string albumArtist = Text(properties, "AlbumArtist");
            string key = app + "|" + title + "|" + artist + "|" + album;
            int status = Convert.ToInt32(WinRT.Get(info, "PlaybackStatus"), invariant);
            int controls = Controls(info);

            double? level = null;
            bool? muted = null;
            AppVolume volume = AppVolumeOf(app);
            if (volume != null)
            {
                level = volume.Level;
                muted = volume.Muted;
            }

            var state = new JsonObject()
                .Str("app", app).Str("title", title).Str("artist", artist).Str("album", album).Str("albumArtist", albumArtist)
                .Num("st", status).Num("pos", position).Num("start", start).Num("end", end).Num("upd", updated)
                .Num("rate", (double?)rate).Num("ctl", controls)
                .Bool("shuffle", shuffle);
            if (repeat.HasValue) state.Num("repeat", repeat.Value); else state.Null("repeat");
            state.Num("vol", level).Bool("mute", muted).Str("key", key);

            return new SessionState
            {
                Json = state.ToString(), Key = key, Title = title, Status = status, Properties = properties,
                Artist = artist, Album = album, Position = position, Start = start, End = end,
                Controls = controls, Shuffle = shuffle, Repeat = repeat
            };
        }

        private static void PublishState(string stateJson, int count)
        {
            string json = Message("state").Num("n", count).Raw("s", stateJson ?? "null").ToString();
            if (json != lastStateJson)
            {
                Send(json);
                lastStateJson = json;
            }
        }

        // --- Artwork -------------------------------------------------------------------------------------

        private static string ImageMime(byte[] bytes)
        {
            if (bytes == null || bytes.Length < 12) return null;
            if (bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4E && bytes[3] == 0x47) return "image/png";
            if (bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF) return "image/jpeg";
            if (bytes[0] == 0x47 && bytes[1] == 0x49 && bytes[2] == 0x46) return "image/gif";
            if (bytes[0] == 0x42 && bytes[1] == 0x4D) return "image/bmp";
            if (bytes[0] == 0x52 && bytes[1] == 0x49 && bytes[2] == 0x46 && bytes[3] == 0x46 &&
                bytes[8] == 0x57 && bytes[9] == 0x45 && bytes[10] == 0x42 && bytes[11] == 0x50) return "image/webp";
            return null;
        }

        private const ulong MaxArtworkBytes = 16000000;

        // Players hand over streams of many classes; going through the WinRT interface types works
        // whatever the stream's class is.
        private static Artwork ReadArtwork(object properties)
        {
            if (properties == null) return new Artwork { Why = "the track details couldn't be read" };
            object reference = null;
            try { reference = WinRT.Get(properties, "Thumbnail"); }
            catch (Exception) { }
            if (reference == null) return new Artwork { Why = "the player shares no artwork" };

            object operation = WinRT.Invoke(WinRT.StreamReference.GetMethod("OpenReadAsync"), reference);
            object stream = WinRT.Wait(operation, WinRT.StreamWithContentType, 4000);
            byte[] bytes = null;
            try
            {
                ulong size = 0;
                try { size = Convert.ToUInt64(WinRT.RandomAccessStream.GetProperty("Size").GetValue(stream, null), invariant); }
                catch (Exception) { }
                if (size > MaxArtworkBytes) return new Artwork { Why = "the artwork is too large (" + size + " bytes)" };
                using (Stream netStream = WinRT.AsStreamForRead(stream))
                using (var memory = new MemoryStream())
                {
                    netStream.CopyTo(memory);
                    bytes = memory.ToArray();
                }
            }
            finally
            {
                var closable = stream as IDisposable;
                if (closable != null)
                {
                    try { closable.Dispose(); }
                    catch (Exception) { }
                }
            }

            string mime = ImageMime(bytes);
            if (mime == null) return new Artwork { Why = "the artwork didn't read as an image (" + (bytes == null ? 0 : bytes.Length) + " bytes)" };
            return new Artwork { Mime = mime, Base64 = Convert.ToBase64String(bytes), Length = bytes.Length };
        }

        // Artwork is read when the track changes and twice more shortly after, because some players
        // (Spotify among them) publish the new title before the new artwork.
        private static string coverKey;
        private static string coverSent;
        private static readonly List<DateTime> coverSchedule = new List<DateTime>();

        private static void UpdateCover(object properties, string key)
        {
            DateTime now = DateTime.UtcNow;
            if (key != coverKey)
            {
                coverKey = key;
                coverSent = null;
                coverSchedule.Clear();
                coverSchedule.Add(now);
                coverSchedule.Add(now.AddMilliseconds(1500));
                coverSchedule.Add(now.AddMilliseconds(4500));
            }
            if (coverSchedule.Count == 0 || now < coverSchedule[0]) return;
            coverSchedule.RemoveAt(0);

            Artwork art;
            try { art = ReadArtwork(properties); }
            catch (Exception error) { art = new Artwork { Why = Why(error) }; }
            string base64 = art.Base64 ?? "";

            if (coverSent != null)
            {
                if (base64 == coverSent) return;
                // Keep artwork we already sent if a later read comes back empty.
                if (base64 == "") return;
            }
            coverSent = base64;

            if (base64 == "") Send(Message("cover").Str("key", key).Null("mime").Null("b64").Str("why", art.Why ?? ""));
            else Send(Message("cover").Str("key", key).Str("mime", art.Mime).Str("b64", base64));
        }

        private static void UpdateSessions()
        {
            List<object> list = AllSessions();
            object session = SelectSession(list);
            if (holding)
            {
                // The shown player is between two songs: leave the widget as it is for now.
                selected = null;
                return;
            }

            selected = session;
            if (session == null)
            {
                shownId = null;
                shownSession = null;
                shownTitle = "";
                shownStatus = -1;
                PublishState(null, 0);
                return;
            }
            string id = AppId(session);
            if (id != pinnedId) pinnedId = null;
            shownId = id;
            shownSession = session;
            SessionState state = ReadSessionState(session);
            shownTitle = state.Title;
            shownStatus = state.Status;
            PublishState(state.Json, list.Count);
            UpdateCover(state.Properties, state.Key);
        }

        // --- Music-only equalizer: VB-CABLE routing ------------------------------------------------------

        private static string lastCableJson = "";
        private static DateTime cableCheckedAt = DateTime.MinValue;
        // CABLE Input's endpoint id from the last check, for "whisper" and "restore".
        private static string cableId;

        // ifChanged: only when something changed since the last report (the 10-second re-check, which
        // notices VB-CABLE installed, removed or switched between 16 and 24 bit in Sound settings).
        private static void SendCableStatus(bool ifChanged)
        {
            cableCheckedAt = DateTime.UtcNow;
            string id = null;
            bool routing = false;
            int bits = 0;
            string why = "";
            if (native)
            {
                try { id = AudioDevices.FindCableInput(); }
                catch (Exception error) { why = Why(error); }
                try { routing = AudioRouting.Available; }
                catch (Exception error) { why = Why(error); }
                if (!routing && why.Length == 0) why = AudioRouting.LastError ?? "";
                if (!string.IsNullOrEmpty(id))
                {
                    try { bits = AudioDevices.CableBits(); }
                    catch (Exception) { bits = 0; }
                }
                cableId = id;
            }
            else
            {
                why = nativeError;
            }
            string json = Message("cable").Str("id", string.IsNullOrEmpty(id) ? null : id).Bool("routing", routing).Num("bits", bits).Str("why", why).ToString();
            if (ifChanged && json == lastCableJson) return;
            lastCableJson = json;
            Send(json);
        }

        private static void SendRouted(string type, string appId, int count, string why, bool exited)
        {
            JsonObject message = Message(type).Str("app", appId).Num("n", count);
            if (!string.IsNullOrEmpty(why)) message.Str("why", why);
            if (exited) message.Bool("exited", true);
            Send(message);
        }

        // A routed player that quits gets its route undone right away (see AudioRouting.TakeExited).
        private static void UpdateRoutes()
        {
            if (!native) return;
            foreach (string app in AudioRouting.TakeExited()) SendRouted("unrouted", app, 1, "", true);
        }

        // --- Commands ------------------------------------------------------------------------------------

        private static void SendAck(string name, bool ok)
        {
            Send(Message("ack").Str("cmd", name).Bool("ok", ok));
        }

        private static double ParseNumber(string text)
        {
            return double.Parse(text, invariant);
        }

        private static void RunCommand(string line)
        {
            string[] parts = Regex.Split(line.Trim(), "\\s+");
            string name = parts[0].ToLowerInvariant();
            string argument = parts.Length > 1 ? parts[1] : "";

            switch (name)
            {
                case "refresh":
                    lastStateJson = "";
                    coverKey = null;
                    return;
                case "cycle":
                    SwitchSession();
                    return;
                case "filter":
                    SetFilter(argument);
                    return;
                case "cable":
                    SendCableStatus(false);
                    return;
                case "route":
                {
                    int count = 0;
                    string why = "";
                    if (!native) why = nativeError;
                    else if (string.IsNullOrEmpty(shownId)) why = "no player is shown";
                    else
                    {
                        count = AudioRouting.Route(shownId, argument);
                        // Its sound now starts a new session on the cable: look for it often for a few seconds.
                        AudioApps.RefreshSoon(4000);
                        if (count == 0) why = AudioRouting.LastError ?? "";
                        if (count == 0 && why.Length == 0) why = "the player isn't playing through any output device yet";
                    }
                    SendRouted("routed", shownId ?? "", count, why, false);
                    return;
                }
                case "unroute":
                {
                    if (!native) return;
                    AudioApps.RefreshSoon(4000);
                    if (argument == "*")
                    {
                        SendRouted("unrouted", "*", AudioRouting.UnrouteAll(), "", false);
                        return;
                    }
                    string app = FromBase64(argument);
                    SendRouted("unrouted", app, AudioRouting.Unroute(app), "", false);
                    return;
                }
                case "whisper":
                case "restore":
                {
                    // The overlay turning a player down on VB-CABLE, or giving its volume back. Only the
                    // cable's sessions are turned down, so the player's volume on the speakers is never
                    // touched (see AudioApps.SetLevelOn and AudioApps.Restore).
                    if (parts.Length < 3 || parts[2].Length == 0) return;
                    string app = FromBase64(parts[2]);
                    double level = ParseNumber(argument);
                    int count = 0;
                    if (native)
                    {
                        if (name == "whisper") count = AudioApps.SetLevelOn(app, level, cableId ?? "");
                        else count = AudioApps.Restore(app, level, cableId ?? "", 0.065);
                    }
                    lastStateJson = "";
                    if (name == "restore") Send(Message("restored").Str("app", app).Num("n", count));
                    else SendAck(name, count > 0);
                    return;
                }
                case "volume":
                case "mute":
                {
                    // The volume-mixer level of the shown player. "volume <level> <base64 app id>" sets a
                    // given player's instead: every session it has, read fresh, since moving it to the
                    // cable starts a new one.
                    bool ok = false;
                    string target = shownId ?? "";
                    bool named = false;
                    if (name == "volume" && parts.Length > 2 && parts[2].Length > 0)
                    {
                        target = FromBase64(parts[2]);
                        named = true;
                    }
                    if (native && target.Length > 0)
                    {
                        if (name == "volume") ok = AudioApps.SetLevel(target, ParseNumber(argument), named) > 0;
                        else ok = AudioApps.SetMuted(shownId ?? "", argument == "1") > 0;
                    }
                    lastStateJson = "";
                    SendAck(name, ok);
                    return;
                }
            }

            object session = selected;
            if (session == null)
            {
                SendAck(name, false);
                return;
            }

            object operation;
            switch (name)
            {
                case "toggle": operation = WinRT.Call(WinRT.Session, session, "TryTogglePlayPauseAsync"); break;
                case "play": operation = WinRT.Call(WinRT.Session, session, "TryPlayAsync"); break;
                case "pause": operation = WinRT.Call(WinRT.Session, session, "TryPauseAsync"); break;
                case "next": operation = WinRT.Call(WinRT.Session, session, "TrySkipNextAsync"); break;
                case "prev": operation = WinRT.Call(WinRT.Session, session, "TrySkipPreviousAsync"); break;
                case "stop": operation = WinRT.Call(WinRT.Session, session, "TryStopAsync"); break;
                case "seek":
                {
                    long ticks = (long)(Math.Max(0, ParseNumber(argument)) * 10000);
                    operation = WinRT.Call(WinRT.Session, session, "TryChangePlaybackPositionAsync", ticks);
                    break;
                }
                case "shuffle": operation = WinRT.Call(WinRT.Session, session, "TryChangeShuffleActiveAsync", argument == "1"); break;
                case "repeat":
                {
                    object mode = Enum.ToObject(WinRT.RepeatMode, int.Parse(argument, invariant));
                    operation = WinRT.Call(WinRT.Session, session, "TryChangeAutoRepeatModeAsync", mode);
                    break;
                }
                default:
                    SendError("Unknown command: " + name);
                    return;
            }
            bool done = Convert.ToBoolean(WinRT.Wait(operation, typeof(bool), 3000), invariant);
            SendAck(name, done);
        }

        // --- Diagnostics ---------------------------------------------------------------------------------

        private static void Diagnose()
        {
            Send("Music Overlayer media bridge diagnostics");
            Send("media-bridge.exe (.NET " + Environment.Version + ") on Windows " + Environment.OSVersion.Version);
            Send(native ? "Native helper: loaded" : "Native helper: NOT loaded. " + nativeError);
            try
            {
                ConnectManager();
            }
            catch (Exception error)
            {
                Send("Media sessions: can't connect. " + Why(error));
                return;
            }

            List<object> all = EverySession();
            string current = "";
            try { current = AppId(CurrentSession()); }
            catch (Exception) { }
            Send("");
            Send("Media sessions: " + all.Count + " (Windows' current one: " + current + ")");
            string[] statusNames = { "closed", "opened", "changing", "stopped", "playing", "paused" };
            string[] repeatNames = { "none", "track", "list" };
            string[] labels = { "play", "pause", "next", "previous", "seek", "shuffle", "repeat", "play/pause" };
            foreach (object session in all)
            {
                string app = AppId(session);
                try
                {
                    SessionState state = ReadSessionState(session);
                    string status = state.Status >= 0 && state.Status < statusNames.Length ? statusNames[state.Status] : "status " + state.Status;
                    Send("");
                    Send("  " + app);
                    Send("    track: '" + state.Title + "' by '" + state.Artist + "' on '" + state.Album + "', " + status);
                    Send("    timeline: " + Math.Round(state.Position / 1000.0) + "s of " + Math.Round((state.End - state.Start) / 1000.0) + "s");
                    var names = new List<string>();
                    for (int bit = 0; bit < labels.Length; bit++) if ((state.Controls & (1 << bit)) != 0) names.Add(labels[bit]);
                    Send("    controls it allows: " + string.Join(", ", names));
                    string shuffle = state.Shuffle.HasValue ? (state.Shuffle.Value ? "on" : "off") : "not reported";
                    string repeat = state.Repeat.HasValue && state.Repeat.Value >= 0 && state.Repeat.Value < repeatNames.Length ? repeatNames[state.Repeat.Value] : "not reported";
                    Send("    shuffle: " + shuffle + ", repeat: " + repeat);
                    Artwork art;
                    try { art = ReadArtwork(state.Properties); }
                    catch (Exception error) { art = new Artwork { Why = Why(error) }; }
                    Send(art.Base64 != null ? "    artwork: " + art.Length + " bytes, " + art.Mime : "    artwork: none. " + art.Why);
                    if (native)
                    {
                        AppVolume volume = AudioApps.Get(app);
                        if (volume.Found) Send("    volume: " + Math.Round(volume.Level * 100) + "%" + (volume.Muted ? ", muted" : "") + " (processes: " + volume.Processes + ")");
                        else Send("    volume: no audio session found for this app");
                    }
                    if (!Allowed(app)) Send("    (hidden by the player filter)");
                }
                catch (Exception error)
                {
                    Send("  " + app + " : couldn't read it. " + Why(error));
                }
            }

            if (native)
            {
                Send("");
                Send("Apps using audio:");
                lock (writeLock) writer.Write(AudioApps.Describe());
                if (!string.IsNullOrEmpty(AudioApps.LastError)) Send("  error: " + AudioApps.LastError);
                Send("");
                Send("Output devices:");
                foreach (KeyValuePair<string, string> output in AudioDevices.Outputs()) Send("  " + output.Value + "  " + output.Key);
                string cable = AudioDevices.FindCableInput();
                Send(!string.IsNullOrEmpty(cable) ? "VB-CABLE: found (" + cable + "), " + AudioDevices.CableBits() + " bit" : "VB-CABLE: not found");
                Send(AudioRouting.Available ? "Per-app routing: available (" + AudioRouting.Variant + " interface)" : "Per-app routing: NOT available. " + AudioRouting.LastError);
            }
        }

        // --- Main loop -----------------------------------------------------------------------------------

        private const string EndOfInput = "\0end";

        private static void ParseArguments(string[] args)
        {
            for (int i = 0; i < args.Length; i++)
            {
                string arg = args[i].ToLowerInvariant();
                string next = i + 1 < args.Length ? args[i + 1] : "";
                if (arg == "-diagnose") diagnose = true;
                else if (arg == "-pollms") { pollMs = int.Parse(next, invariant); i++; }
                else if (arg == "-idlepollms") { idlePollMs = int.Parse(next, invariant); i++; }
                else if (arg == "-filter") { SetFilter(next); i++; }
            }
        }

        [STAThread]
        public static int Main(string[] args)
        {
            var utf8 = new UTF8Encoding(false);
            writer = new StreamWriter(Console.OpenStandardOutput(), utf8);
            writer.AutoFlush = true;

            ParseArguments(args);
            if (!diagnose) Send(Message("hello").Str("bridge", "exe").Str("clr", Environment.Version.ToString()).Str("os", Environment.OSVersion.Version.ToString()));

            try
            {
                WinRT.Load();
            }
            catch (Exception error)
            {
                Send(Message("fatal").Str("message", "Windows media controls aren't available on this PC: " + Why(error)));
                return 3;
            }

            InitializeNative();
            if (!diagnose)
            {
                if (native) Send(Message("native").Bool("ok", true).Str("from", "built in").Num("ms", 0));
                else Send(Message("native").Bool("ok", false).Str("message", nativeError).Num("ms", 0));
            }

            if (diagnose)
            {
                Diagnose();
                return 0;
            }
            SendCableStatus(false);

            // Commands are read on their own thread and handled here, between two reads of the sessions.
            var lines = new BlockingCollection<string>();
            var reader = new Thread(() =>
            {
                try
                {
                    var input = new StreamReader(Console.OpenStandardInput(), utf8);
                    string line;
                    while ((line = input.ReadLine()) != null) lines.Add(line);
                    lines.Add(EndOfInput);
                }
                catch (Exception)
                {
                    // Can't read commands any more; keep reporting state.
                    SendError("Stopped reading commands.");
                }
            });
            reader.IsBackground = true;
            reader.Start();

            DateTime nextPoll = DateTime.UtcNow;
            int failures = 0;
            while (true)
            {
                int waitMs = (int)Math.Max(0, Math.Min(1000, (nextPoll - DateTime.UtcNow).TotalMilliseconds));
                string line;
                if (lines.TryTake(out line, waitMs))
                {
                    if (line == EndOfInput) break;  // stdin closed: the widget has quit (or crashed)
                    if (line.Trim().Length > 0)
                    {
                        try
                        {
                            if (manager == null) ConnectManager();
                            RunCommand(line);
                        }
                        catch (Exception error)
                        {
                            SendError("Command failed: " + Why(error));
                        }
                    }
                    nextPoll = DateTime.UtcNow.AddMilliseconds(150);
                    continue;
                }

                if (DateTime.UtcNow < nextPoll) continue;

                try
                {
                    if (manager == null) ConnectManager();
                    UpdateSessions();
                    failures = 0;
                }
                catch (Exception error)
                {
                    failures++;
                    SendError("Couldn't read media sessions: " + Why(error));
                    if (failures >= 5)
                    {
                        manager = null;
                        failures = 0;
                    }
                }
                try { UpdateRoutes(); }
                catch (Exception error) { SendError("Couldn't check routed players: " + Why(error)); }
                // Every 5 s: this process's own CPU and memory, for the overlay's usage total. It also
                // tells the widget the bridge is alive (it restarts a bridge that goes quiet for too long).
                if ((DateTime.UtcNow - lastUsageAt).TotalSeconds >= 5) SendUsage();
                if (native && (DateTime.UtcNow - cableCheckedAt).TotalSeconds >= 10)
                {
                    try { SendCableStatus(true); }
                    catch (Exception error) { SendError("Couldn't check VB-CABLE: " + Why(error)); }
                }

                // Read often while music plays; when it doesn't, nothing moves, so read less.
                int interval = shownStatus == 4 ? pollMs : idlePollMs;
                nextPoll = DateTime.UtcNow.AddMilliseconds(interval);
            }

            // Whatever happened to the widget, the music goes back to the normal output device.
            if (native)
            {
                try { AudioRouting.UnrouteAll(); }
                catch (Exception) { }
            }
            return 0;
        }
    }
}
