package org.memobaton.android;

import android.net.Uri;
import android.webkit.ValueCallback;
import java.util.ArrayList;
import org.junit.Test;
import static org.junit.Assert.*;

public final class RulePickerTest {
    private final MainActivity.RulePicker picker = new MainActivity.RulePicker();
    private final String[] json = {"application/json"};
    private final ArrayList<Uri[]> calls = new ArrayList<>();

    @Test public void cancelThenReselectAndDeliverOnlyOnce() {
        assertFalse(picker.begin(new String[]{"*/*"}, calls::add));
        assertFalse(picker.begin(new String[]{"application/json", "audio/wav"}, calls::add));
        assertTrue(picker.begin(json, calls::add));
        assertFalse(picker.begin(json, calls::add));
        picker.returned();
        picker.cancel();
        assertTrue(picker.begin(json, calls::add));
        ValueCallback<Uri[]> current = picker.returned();
        Uri[] selected = new Uri[1];
        picker.finish(current, selected);
        picker.finish(current, selected);
        picker.cancel();
        assertEquals(2, calls.size());
        assertNull(calls.get(0));
        assertSame(selected, calls.get(1));
    }

    @Test public void navigationOrDestructionDropsLatePickerAndReadResults() {
        assertTrue(picker.begin(json, calls::add));
        picker.cancel();
        assertFalse(picker.begin(json, calls::add));
        assertNull(picker.returned());
        assertTrue(picker.begin(json, calls::add));
        ValueCallback<Uri[]> stale = picker.returned();
        picker.cancel();
        assertTrue(picker.begin(json, calls::add));
        picker.finish(stale, new Uri[1]);
        assertEquals(2, calls.size());
        assertNull(calls.get(0));
        assertNull(calls.get(1));
        assertNotNull(picker.returned());
    }
}
