package org.speedroll9.artemis;

import android.content.Intent;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.Bundle;
import android.widget.Toast;
import java.net.Inet4Address;
import org.libsdl.app.SDLActivity;

/** SDL owns the surface, IME, touch, controllers and native thread lifetime. */
public final class ArtemisActivity extends SDLActivity {
    private String launch = "";

    @Override protected String[] getLibraries() {
        return new String[] { "SDL3", "Artemis" };
    }

    @Override protected void onCreate(Bundle state) {
        Intent intent = getIntent();
        if (state == null && Intent.ACTION_VIEW.equals(intent.getAction())
                && !intent.hasCategory(Intent.CATEGORY_LAUNCHER)
                && (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0) {
            String url = intent.getDataString();
            if (url != null && url.length() <= 8192 && url.startsWith("moonlightswitch://launch?")) {
                launch = url;
            }
        }
        // SDLActivity otherwise treats intent data as a dropped file. Never
        // expose extras, content URIs or a launch URL to that second path.
        setIntent(new Intent(Intent.ACTION_MAIN));
        super.onCreate(state);
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(new Intent(Intent.ACTION_MAIN));
        if (Intent.ACTION_VIEW.equals(intent.getAction())) {
            Toast.makeText(this, "Close Artemis before opening a new launch link.",
                    Toast.LENGTH_SHORT).show();
        }
    }

    @Override protected String[] getArguments() {
        String[] args = { launch, "", "" };
        launch = "";
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        if (cm == null) return args;
        Network network = cm.getActiveNetwork();
        if (network == null) return args;
        NetworkCapabilities caps = cm.getNetworkCapabilities(network);
        if (caps == null || !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                || !(caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))) return args;
        LinkProperties properties = cm.getLinkProperties(network);
        if (properties == null) return args;
        for (LinkAddress link : properties.getLinkAddresses()) {
            if (link.getAddress() instanceof Inet4Address) {
                args[1] = link.getAddress().getHostAddress();
                args[2] = Integer.toString(link.getPrefixLength());
                break;
            }
        }
        return args;
    }
}
