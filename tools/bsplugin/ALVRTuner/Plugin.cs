using System;
using System.Globalization;
using System.IO;
using System.Text;
using IPA;
using UnityEngine;
using UnityEngine.SceneManagement;
using IPALogger = IPA.Logging.Logger;

namespace ALVRTuner
{
    /// <summary>
    /// Tells the PC-side tuner whether a song is loaded.
    ///
    /// The plugin deliberately does not touch scoring, controllers or settings: replays already
    /// carry per-note data, and only the tuner writes ALVR settings. This keeps the plugin stable
    /// across game updates (it only uses Unity's scene API) and safe for ranked play.
    /// </summary>
    [Plugin(RuntimeOptions.SingleStartInit)]
    public class Plugin
    {
        internal static IPALogger Log { get; private set; }
        internal static string StatePath { get; private set; }

        [Init]
        public Plugin(IPALogger logger)
        {
            Log = logger;
        }

        [OnStart]
        public void OnApplicationStart()
        {
            try
            {
                var userData = Path.GetFullPath(
                    Path.Combine(Application.dataPath, "..", "UserData", "ALVRTuner")
                );
                Directory.CreateDirectory(userData);
                StatePath = Path.Combine(userData, "state.json");

                var host = new GameObject("ALVRTuner");
                UnityEngine.Object.DontDestroyOnLoad(host);
                host.AddComponent<TunerBehaviour>();

                Log.Info("ALVR tuner plugin writing " + StatePath);
            }
            catch (Exception e)
            {
                Log.Error("ALVR tuner plugin failed to start: " + e);
            }
        }
    }

    public class TunerBehaviour : MonoBehaviour
    {
        // Beat Saber runs gameplay in "Gameplay"; older builds used "GameplayCore".
        private static readonly string[] GameplayScenes = { "Gameplay", "GameplayCore" };

        private string currentScene = "Unknown";
        private float nextWrite;

        private void Awake()
        {
            currentScene = SceneManager.GetActiveScene().name;
            SceneManager.activeSceneChanged += OnSceneChanged;
            WriteState();
        }

        private void OnDestroy()
        {
            SceneManager.activeSceneChanged -= OnSceneChanged;
        }

        private void OnSceneChanged(Scene from, Scene to)
        {
            currentScene = to.name;
            WriteState();
        }

        private void Update()
        {
            if (Time.realtimeSinceStartup < nextWrite)
            {
                return;
            }
            nextWrite = Time.realtimeSinceStartup + 1f;
            WriteState();
        }

        private void WriteState()
        {
            try
            {
                var json = new StringBuilder(160)
                    .Append("{\"plugin\":\"alvr-tuner\",")
                    .Append("\"in_level\":")
                    .Append(IsGameplayScene(currentScene) ? "true" : "false")
                    .Append(",\"scene\":\"")
                    .Append(currentScene)
                    .Append("\",\"song_time\":")
                    .Append((Time.time).ToString("0.###", CultureInfo.InvariantCulture))
                    .Append(",\"updated_unix_ms\":")
                    .Append(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds())
                    .Append('}')
                    .ToString();

                File.WriteAllText(Plugin.StatePath, json);
            }
            catch (Exception e)
            {
                Plugin.Log.Warn("ALVR tuner plugin could not write state: " + e.Message);
            }
        }

        private static bool IsGameplayScene(string scene)
        {
            foreach (var name in GameplayScenes)
            {
                if (string.Equals(scene, name, StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            return false;
        }
    }
}
