package org.memobaton.android;

import org.junit.Test;
import org.w3c.dom.Element;
import org.w3c.dom.NodeList;

import java.io.File;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;

import javax.xml.parsers.DocumentBuilderFactory;

import static org.junit.Assert.*;
import static org.memobaton.android.MemoBatonHostService.*;

public final class NativeUiTest {
    @Test public void onlyChineseUsesChineseResources() {
        assertEquals("zh", NativeStrings.language(Locale.SIMPLIFIED_CHINESE));
        assertEquals("zh", NativeStrings.language(Locale.TRADITIONAL_CHINESE));
        assertEquals("zh", NativeStrings.language(Locale.forLanguageTag("zh-Hant-HK")));
        assertEquals("en", NativeStrings.language(Locale.US));
        assertEquals("en", NativeStrings.language(Locale.JAPAN));
        assertEquals("en", NativeStrings.language(Locale.ROOT));
    }

    @Test public void backgroundSettingsRequireBundledResumedLocalUiAndKnownPage() {
        for (String page : new String[]{"app", "battery"}) {
            assertTrue(MainActivity.canOpenBackgroundSettings(true, true, "local", page));
            assertFalse(MainActivity.canOpenBackgroundSettings(false, true, "local", page));
            assertFalse(MainActivity.canOpenBackgroundSettings(true, false, "local", page));
            assertFalse(MainActivity.canOpenBackgroundSettings(true, true, "remote", page));
        }
        assertFalse(MainActivity.canOpenBackgroundSettings(true, true, "local", null));
        assertFalse(MainActivity.canOpenBackgroundSettings(true, true, "local", "intent://other"));
    }

    @Test public void runningTitleRequiresLiveReadyHubIndependentOfRecording() {
        assertFalse(showRunning(false, "none", false));
        assertFalse(showRunning(false, RUNTIME_RUST, true));
        assertTrue(showRunning(true, RUNTIME_RUST, true));
        assertEquals(0, recordingText(ContinuousRecorder.STATE_IDLE));
        assertEquals(0, recordingText(ContinuousRecorder.STATE_RECORDING));
        assertEquals(R.string.rec_paused, recordingText(ContinuousRecorder.STATE_PAUSED));
        assertEquals(R.string.rec_interrupted, recordingText(ContinuousRecorder.STATE_INTERRUPTED));
        assertFalse(showRunning(true, RUNTIME_RUST, false));
        assertFalse(showRunning(false, RUNTIME_RUST, false));
    }

    @Test public void independentNotificationTitlesAcrossRepeatedStartsAndStops() {
        assertNotEquals(HOST_NOTIFICATION_ID, AUDIO_NOTIFICATION_ID);
        for (int cycle = 0; cycle < 2; cycle++) {
            for (boolean hub : new boolean[]{false, true, false}) {
                for (boolean mic : new boolean[]{false, true, false}) {
                    assertEquals(hub ? R.string.running_title : R.string.app_name,
                            statusTitle(HOST_NOTIFICATION_ID, hub, mic));
                    assertEquals(mic ? R.string.audio_title : R.string.app_name,
                            statusTitle(AUDIO_NOTIFICATION_ID, hub, mic));
                }
            }
        }
    }

    private static Map<String, String> strings(String folder) throws Exception {
        NodeList nodes = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(new File("src/main/res/" + folder + "/strings.xml")).getElementsByTagName("string");
        Map<String, String> result = new HashMap<>();
        for (int i = 0; i < nodes.getLength(); i++) {
            Element element = (Element) nodes.item(i);
            result.put(element.getAttribute("name"), element.getTextContent());
        }
        return result;
    }

    @Test public void notificationTitlesAndResourceKeysMatch() throws Exception {
        Map<String, String> en = strings("values");
        Map<String, String> zh = strings("values-zh");
        assertEquals(en.keySet(), zh.keySet());
        assertEquals("MemoBaton is recording audio", String.format(en.get("audio_title"), en.get("app_name")));
        assertEquals("续记正在收音", String.format(zh.get("audio_title"), zh.get("app_name")));
        assertEquals("MemoBaton is running", String.format(en.get("running_title"), en.get("app_name")));
        assertEquals("续记正在运行", String.format(zh.get("running_title"), zh.get("app_name")));
    }
}
