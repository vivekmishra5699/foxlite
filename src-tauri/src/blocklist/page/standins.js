// What a page gets in the place of a script the block lists refuse, when it
// wouldn't work without an answer: a filter names one of these
// (`$redirect=name`). They have the outside of what they stand in for, as its
// makers document it, and nothing in them: no ad, no tracker, no request.
//
// The parts (`mod.rs`) start with a line `//# name other-name…`.

//# noopjs noop.js abp-resource:blank-js
(() => {})();

//# google-ima.js google-ima3 google-ima3.js
// Google's ads for video players (IMA SDK for HTML5): every ad there is, is
// over at once, and the video goes on.
(() => {
  const google = (window.google ||= {});
  if (google.ima?.VERSION) return;

  const events = (names) => Object.fromEntries(names.map((n) => [n.toUpperCase(), n]));
  const camel = (names) =>
    Object.fromEntries(names.map((n) => [n, n.toLowerCase().replace(/_(\w)/g, (_, c) => c.toUpperCase())]));

  class Target {
    #heard = new Map();
    addEventListener(types, f, _options, self) {
      for (const type of [types].flat()) {
        if (!this.#heard.has(type)) this.#heard.set(type, []);
        this.#heard.get(type).push([f, self]);
      }
    }
    removeEventListener(types, f) {
      for (const type of [types].flat())
        this.#heard.set(type, (this.#heard.get(type) ?? []).filter(([g]) => g !== f));
    }
    dispatchEvent(event) {
      for (const [f, self] of [...(this.#heard.get(event.type) ?? [])]) {
        try {
          f.call(self ?? this, event);
        } catch (e) {
          console.error(e);
        }
      }
    }
  }

  class AdEvent {
    static Type = {
      ...camel([
        "AD_CAN_PLAY", "AD_METADATA", "ALL_ADS_COMPLETED", "CLICK", "DURATION_CHANGE", "FIRST_QUARTILE",
        "IMPRESSION", "INTERACTION", "LINEAR_CHANGED", "LOG", "MIDPOINT", "SKIPPABLE_STATE_CHANGED",
        "THIRD_QUARTILE", "USER_CLOSE", "VIDEO_CLICKED", "VIDEO_ICON_CLICKED", "VIEWABLE_IMPRESSION",
        "VOLUME_CHANGED", "CONTENT_PAUSE_REQUESTED", "CONTENT_RESUME_REQUESTED",
      ]),
      AD_BREAK_READY: "adBreakReady",
      AD_BREAK_FETCH_ERROR: "adBreakFetchError",
      AD_BUFFERING: "adBuffering",
      AD_PROGRESS: "adProgress",
      COMPLETE: "complete",
      EXPANDED_CHANGED: "expandedChanged",
      LOADED: "loaded",
      PAUSED: "pause",
      RESUMED: "resume",
      SKIPPED: "skip",
      STARTED: "start",
      VOLUME_MUTED: "mute",
    };
    constructor(type, ad = new Ad()) {
      this.type = type;
      this.ad = ad;
    }
    getAd() { return this.ad; }
    getAdData() { return {}; }
  }

  class AdPodInfo {
    getAdPosition() { return 1; }
    getIsBumper() { return false; }
    getMaxDuration() { return -1; }
    getPodIndex() { return 0; }
    getTimeOffset() { return 0; }
    getTotalAds() { return 1; }
  }

  class Ad {
    #pod = new AdPodInfo();
    getAdId() { return ""; }
    getAdPodInfo() { return this.#pod; }
    getAdSystem() { return ""; }
    getAdvertiserName() { return ""; }
    getApiFramework() { return null; }
    getCompanionAds() { return []; }
    getContentType() { return ""; }
    getCreativeAdId() { return ""; }
    getCreativeId() { return ""; }
    getDealId() { return ""; }
    getDescription() { return ""; }
    getDuration() { return 0; }
    getHeight() { return 0; }
    getMediaUrl() { return null; }
    getMinSuggestedDuration() { return 0; }
    getSkipTimeOffset() { return -1; }
    getSurveyUrl() { return null; }
    getTitle() { return ""; }
    getTraffickingParameters() { return {}; }
    getTraffickingParametersString() { return ""; }
    getUiElements() { return []; }
    getUniversalAdIds() { return []; }
    getUniversalAdIdRegistry() { return "unknown"; }
    getUniversalAdIdValue() { return "unknown"; }
    getVastMediaBitrate() { return 0; }
    getVastMediaHeight() { return 0; }
    getVastMediaWidth() { return 0; }
    getWidth() { return 0; }
    getWrapperAdIds() { return []; }
    getWrapperAdSystems() { return []; }
    getWrapperCreativeIds() { return []; }
    isLinear() { return true; }
    isSkippable() { return true; }
    isUiDisabled() { return false; }
  }

  class AdsManager extends Target {
    #volume = 1;
    #over = false;
    init() {}
    start() {
      const T = AdEvent.Type;
      const ad = new Ad();
      const all = [
        T.LOADED, T.CONTENT_PAUSE_REQUESTED, T.STARTED, T.IMPRESSION, T.FIRST_QUARTILE, T.MIDPOINT,
        T.THIRD_QUARTILE, T.COMPLETE, T.CONTENT_RESUME_REQUESTED, T.ALL_ADS_COMPLETED,
      ];
      setTimeout(() => {
        for (const type of all) if (!this.#over) this.dispatchEvent(new AdEvent(type, ad));
      });
    }
    destroy() { this.#over = true; }
    stop() {}
    pause() {}
    resume() {}
    skip() {}
    collapse() {}
    expand() {}
    focus() {}
    resize() {}
    clicked() {}
    discardAdBreak() {}
    updateAdsRenderingSettings() {}
    configureAdsManager() {}
    getAdSkippableState() { return false; }
    getCuePoints() { return []; }
    getRemainingTime() { return 0; }
    getVolume() { return this.#volume; }
    setVolume(v) { this.#volume = v; }
    isCustomClickTrackingUsed() { return false; }
    isCustomPlaybackUsed() { return false; }
  }

  class AdsManagerLoadedEvent {
    static Type = { ADS_MANAGER_LOADED: "adsManagerLoaded" };
    constructor(type, manager, context) {
      this.type = type;
      this.manager = manager;
      this.context = context;
    }
    getAdsManager() { return this.manager; }
    getUserRequestContext() { return this.context; }
  }

  class ImaSdkSettings {
    #kept = {};
    getCompanionBackfill() { return "always"; }
    setCompanionBackfill() {}
    getDisableCustomPlaybackForIOS10Plus() { return false; }
    setDisableCustomPlaybackForIOS10Plus() {}
    getFeatureFlags() { return this.#kept.flags ?? {}; }
    setFeatureFlags(f) { this.#kept.flags = f; }
    getLocale() { return this.#kept.locale ?? "en"; }
    setLocale(l) { this.#kept.locale = l; }
    getNumRedirects() { return this.#kept.redirects ?? 4; }
    setNumRedirects(n) { this.#kept.redirects = n; }
    getPlayerType() { return this.#kept.type ?? ""; }
    setPlayerType(t) { this.#kept.type = t; }
    getPlayerVersion() { return this.#kept.version ?? ""; }
    setPlayerVersion(v) { this.#kept.version = v; }
    getPpid() { return this.#kept.ppid ?? null; }
    setPpid(p) { this.#kept.ppid = p; }
    getVpaidMode() { return this.#kept.vpaid ?? 1; }
    setVpaidMode(m) { this.#kept.vpaid = m; }
    isVpaidAdapter() { return false; }
    isCookiesEnabled() { return false; }
    setCookiesEnabled() {}
    setAutoPlayAdBreaks() {}
    setSameAppKeyEnabled() {}
    setSessionId() {}
    setVpaidAllowed() {}
  }
  ImaSdkSettings.CompanionBackfillMode = { ALWAYS: "always", ON_MASTER_AD: "on_master_ad" };
  ImaSdkSettings.VpaidMode = { DISABLED: 0, ENABLED: 1, INSECURE: 2 };

  const settings = new ImaSdkSettings();

  class AdsLoader extends Target {
    getSettings() { return settings; }
    getVersion() { return google.ima.VERSION; }
    contentComplete() {}
    destroy() {}
    requestAds(_request, context) {
      const { ADS_MANAGER_LOADED } = AdsManagerLoadedEvent.Type;
      setTimeout(() =>
        this.dispatchEvent(new AdsManagerLoadedEvent(ADS_MANAGER_LOADED, new AdsManager(), context)),
      );
    }
  }

  class AdDisplayContainer {
    constructor(container) {
      // (Pages look for the box the ads would be in.)
      container?.appendChild?.(document.createElement("div"));
    }
    initialize() {}
    destroy() {}
  }

  class AdError extends Error {
    static ErrorCode = {
      ADS_REQUEST_NETWORK_ERROR: 1012, FAILED_TO_REQUEST_ADS: 1005, INVALID_ARGUMENTS: 1101,
      UNKNOWN_ERROR: 900, VAST_EMPTY_RESPONSE: 1009, VAST_NO_ADS_AFTER_WRAPPER: 303,
      VIDEO_PLAY_ERROR: 400, VPAID_ERROR: 901,
    };
    static Type = { AD_LOAD: "adLoadError", AD_PLAY: "adPlayError" };
    getErrorCode() { return 900; }
    getInnerError() { return null; }
    getMessage() { return this.message; }
    getType() { return "adLoadError"; }
    getVastErrorCode() { return 900; }
  }

  google.ima = {
    ...google.ima,
    VERSION: "3.700.0",
    settings,
    Ad,
    AdDisplayContainer,
    AdError,
    AdErrorEvent: class {
      static Type = { AD_ERROR: "adError" };
      type = "adError";
      getError() { return new AdError(""); }
      getUserRequestContext() { return {}; }
    },
    AdEvent,
    AdPodInfo,
    AdProgressData: class {},
    AdsLoader,
    AdsManager,
    AdsManagerLoadedEvent,
    AdsRenderingSettings: class {},
    AdsRequest: class {
      setAdWillAutoPlay() {}
      setAdWillPlayMuted() {}
      setContinuousPlayback() {}
    },
    CompanionAd: class {
      getAdSlotId() { return ""; }
      getContent() { return ""; }
      getContentType() { return ""; }
      getHeight() { return 1; }
      getWidth() { return 1; }
    },
    CompanionAdSelectionSettings: Object.assign(class {}, {
      CreativeType: { ALL: "All", FLASH: "Flash", IMAGE: "Image" },
      ResourceType: { ALL: "All", HTML: "Html", IFRAME: "IFrame", STATIC: "Static" },
      SizeCriteria: { IGNORE: "IgnoreSize", SELECT_EXACT_MATCH: "SelectExactMatch", SELECT_NEAR_MATCH: "SelectNearMatch" },
    }),
    CustomContentLoadedEvent: class {
      static Type = { CUSTOM_CONTENT_LOADED: "deprecated-event" };
    },
    ImaSdkSettings,
    OmidAccessMode: { DOMAIN: "domain", FULL: "full", LIMITED: "limited" },
    OmidVerificationVendor: { OTHER: 1, GOOGLE: 9 },
    UiElements: { AD_ATTRIBUTION: "adAttribution", COUNTDOWN: "countdown" },
    UniversalAdIdInfo: class {
      getAdIdRegistry() { return ""; }
      getAdIdValue() { return ""; }
    },
    ViewMode: { FULLSCREEN: "fullscreen", NORMAL: "normal" },
    dai: google.ima?.dai ?? {},
  };
})();

//# googletagservices_gpt.js googletagservices.com/gpt.js
// Google's ads for publishers (GPT): slots that stay empty.
(() => {
  const chain = (names, more) => {
    const o = {};
    for (const n of names) o[n] = () => o;
    return Object.assign(o, more);
  };
  const slots = [];
  const slot = (path = "", sizes = [], id = "") => {
    const targeting = new Map();
    const s = chain(["addService", "clearCategoryExclusions", "defineSizeMapping", "setCategoryExclusion",
      "setClickUrl", "setCollapseEmptyDiv", "setConfig", "setForceSafeFrame", "setSafeFrameConfig"], {
      clearTargeting: (key) => (key === undefined ? targeting.clear() : targeting.delete(key), s),
      get: () => null,
      getAdUnitPath: () => path,
      getAttributeKeys: () => [],
      getCategoryExclusions: () => [],
      getConfig: () => ({}),
      getDomId: () => id,
      getHtml: () => "",
      getResponseInformation: () => null,
      getSizes: () => [],
      getSlotElementId: () => id,
      getSlotId: () => ({ getAdUnitPath: () => path, getDomId: () => id, getId: () => id, getName: () => path }),
      getTargeting: (key) => targeting.get(key) ?? [],
      getTargetingKeys: () => [...targeting.keys()],
      set: () => s,
      setTargeting: (key, value) => (targeting.set(key, [value].flat()), s),
      updateTargetingFromMap: () => s,
    });
    slots.push(s);
    return s;
  };
  const targeting = new Map();
  const pubads = chain(["clearCategoryExclusions", "clearTagForChildDirectedTreatment", "setCategoryExclusion",
    "setCentering", "setCookieOptions", "setForceSafeFrame", "setImaContent", "setLocation", "setPrivacySettings",
    "setPublisherProvidedId", "setRequestNonPersonalizedAds", "setSafeFrameConfig", "setTagForChildDirectedTreatment",
    "setTagForUnderAgeOfConsent", "setVideoContent", "addEventListener"], {
    clear: () => true,
    clearTargeting: (key) => (key === undefined ? targeting.clear() : targeting.delete(key), pubads),
    collapseEmptyDivs: () => true,
    defineOutOfPagePassback: () => slot(),
    definePassback: () => slot(),
    disableInitialLoad: () => {},
    display: () => {},
    enableAsyncRendering: () => true,
    enableLazyLoad: () => {},
    enableSingleRequest: () => true,
    enableSyncRendering: () => true,
    enableVideoAds: () => {},
    get: () => null,
    getAttributeKeys: () => [],
    getImaContent: () => ({ cmsid: "", vid: "" }),
    getName: () => "publisher_ads",
    getSlots: () => slots,
    getTargeting: (key) => targeting.get(key) ?? [],
    getTargetingKeys: () => [...targeting.keys()],
    getVideoContent: () => null,
    isInitialLoadDisabled: () => true,
    isSRA: () => true,
    refresh: () => {},
    removeEventListener: () => true,
    set: () => pubads,
    setTargeting: (key, value) => (targeting.set(key, [value].flat()), pubads),
    updateCorrelator: () => {},
  });
  const other = (name) => chain(["addEventListener", "setContent", "setRefreshUnfilledSlots"], {
    enableSyncLoading: () => {},
    getName: () => name,
    getSlots: () => [],
  });
  const [companionAds, content] = [other("companion_ads"), other("content")];

  const tag = (window.googletag ||= {});
  const waiting = Array.isArray(tag.cmd) ? tag.cmd : [];
  Object.assign(tag, {
    apiReady: true,
    pubadsReady: true,
    companionAds: () => companionAds,
    content: () => content,
    pubads: () => pubads,
    defineSlot: slot,
    defineOutOfPageSlot: (path, id) => slot(path, [], id),
    defineUnit: slot,
    destroySlots: () => true,
    disablePublisherConsole: () => {},
    display: () => {},
    enableServices: () => {},
    getConfig: () => ({}),
    getVersion: () => "",
    openConsole: () => {},
    setAdIframeTitle: () => {},
    setConfig: () => {},
    secureSignalProviders: { push: () => {}, clearAllCache: () => {} },
    sizeMapping: () => {
      const made = { addSize: () => made, build: () => [] };
      return made;
    },
    enums: { OutOfPageFormat: {}, RewardedPayload: {}, TrafficSource: {} },
    cmd: {
      push: (...all) => {
        for (const f of all) {
          try {
            f();
          } catch (e) {
            console.error(e);
          }
        }
        return 1;
      },
    },
  });
  tag.cmd.push(...waiting);
})();

//# googletagmanager_gtm.js googletagmanager.com/gtm.js
// Google's tag manager. Pages wait for it to say that an event was sent.
(() => {
  const layer = (window.dataLayer ||= []);
  const answer = (item) => {
    const called = [item?.eventCallback, item?.[2]?.event_callback];
    for (const f of called) if (typeof f === "function") setTimeout(f, 1);
  };
  layer.hide?.end?.();
  for (const item of layer) answer(item);
  const { push } = layer;
  layer.push = (...items) => {
    items.forEach(answer);
    return push.apply(layer, items);
  };
})();

//# google-analytics_analytics.js google-analytics.com/analytics.js
// Google's analytics.js: `ga(…)` that counts nothing and says it did.
(() => {
  const name = window.GoogleAnalyticsObject || "ga";
  const waiting = window[name]?.q ?? [];
  const tracker = {
    get: () => undefined,
    set: () => {},
    send: (...args) => answer(args),
  };
  const answer = (args) => {
    const options = args[args.length - 1];
    const f = options?.hitCallback;
    if (typeof f === "function") setTimeout(f, 1);
  };
  const ga = (...args) => {
    if (typeof args[0] === "function") return void args[0](tracker);
    answer(args);
  };
  Object.assign(ga, {
    create: () => tracker,
    getAll: () => [tracker],
    getByName: () => tracker,
    loaded: true,
    remove: () => {},
  });
  window[name] = ga;
  window.dataLayer?.hide?.end?.();
  for (const args of waiting) {
    try {
      ga(...args);
    } catch {}
  }
})();

//# google-analytics_ga.js google-analytics.com/ga.js
// The one before it: `_gaq` and `_gat`.
(() => {
  const nothing = () => {};
  const tracker = new Proxy({}, { get: (_, name) => (name === "_getLinkerUrl" ? (url) => url : nothing) });
  const run = (item) => {
    if (typeof item === "function") item();
    else if (Array.isArray(item) && item[0] === "_link") location.assign(item[1]);
    else if (Array.isArray(item) && item[0] === "_set" && item[1] === "hitCallback") item[2]?.();
  };
  const waiting = Array.isArray(window._gaq) ? window._gaq : [];
  window._gat = { _anonymizeIP: nothing, _createTracker: () => tracker, _getTracker: () => tracker,
    _getTrackerByName: () => tracker, _getTrackers: () => [tracker], _forceSSL: nothing };
  window._gaq = {
    _createAsyncTracker: () => tracker,
    _getAsyncTracker: () => tracker,
    push: (...items) => {
      for (const item of items) {
        try {
          run(item);
        } catch {}
      }
      return 0;
    },
  };
  window._gaq.push(...waiting);
})();

//# google-analytics_cx_api.js google-analytics.com/cx/api.js
window.cxApi = {
  chooseVariation: () => 0,
  getChosenVariation: () => 0,
  setAllowHash: () => {},
  setChosenVariation: () => {},
  setCookiePath: () => {},
  setDomainName: () => {},
};

//# googlesyndication_adsbygoogle.js googlesyndication.com/adsbygoogle.js
// AdSense: its boxes count as filled.
(() => {
  const fill = () => {
    for (const box of document.querySelectorAll("ins.adsbygoogle:not([data-adsbygoogle-status])")) {
      box.setAttribute("data-adsbygoogle-status", "done");
      box.setAttribute("data-ad-status", "filled");
      const frame = document.createElement("iframe");
      frame.style.cssText = "width:0!important;height:0!important;border:0!important";
      box.append(frame);
    }
  };
  window.adsbygoogle = { loaded: true, push: fill };
  document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", fill) : fill();
})();

//# amazon_apstag.js
// Amazon's auctions: no bids.
(() => {
  const waiting = window.apstag?._Q ?? [];
  const done = (f, value) => typeof f === "function" && setTimeout(() => f(value), 1);
  window.apstag = {
    _Q: { push: (item) => run(item) },
    fetchBids: (_, f) => {
      done(f, []);
      return Promise.resolve([]);
    },
    init: (_, f) => done(f),
    renderImp: () => {},
    rpa: (_, f) => done(f),
    setDisplayBids: () => {},
    targetingKeys: () => [],
    upa: (_, f) => done(f),
    dpa: (f) => done(f),
  };
  // (How calls are kept until it is there: ["i" or "f", their arguments].)
  const run = ([what, args]) => (what === "f" ? apstag.fetchBids(...args) : apstag.init(...args));
  for (const item of waiting) {
    try {
      run(item);
    } catch {}
  }
})();

//# amazon-adsystem.com/aax2/amzn_ads.js amazon_ads.js
window.amznads = {
  appendScriptTag: () => {},
  appendTargetingToAdServerUrl: (url) => url ?? "",
  appendTargetingToQueryString: (query) => query ?? "",
  clearTargetingFromGPTAsync: () => {},
  doAllTask: () => {},
  doGetAdsAsync: () => {},
  doTask: () => {},
  detectIframeAndGetURL: () => {},
  getAds: () => {},
  getAdsAsync: () => {},
  getAdForSlot: () => {},
  getAdsCallback: () => {},
  getDisplayAds: () => {},
  getDisplayAdsAsync: () => {},
  getDisplayAdsCallback: () => {},
  getKeys: () => [],
  getReferrerURL: () => "",
  getScriptSource: () => "",
  getTargeting: () => ({}),
  getTokens: () => [],
  getValidMilliseconds: () => 0,
  getVideoAds: () => {},
  getVideoAdsAsync: () => {},
  getVideoAdsCallback: () => {},
  handleCallBack: () => {},
  hasAds: () => false,
  renderAd: () => {},
  saveAds: () => {},
  setTargeting: () => {},
  setTargetingForGPTAsync: () => {},
  setTargetingForGPTSync: () => {},
  tryGetAdsAsync: () => {},
  updateAds: () => {},
};
window.amzn_ads = () => {};
window.aax_write = () => {};
window.aax_render_ad = () => {};

//# prebid-ads.js ads.js
// A name made to be blocked: pages look whether it ran.
window.canRunAds = true;
window.isAdBlockActive = false;

//# doubleclick_instream_ad_status.js doubleclick.net/instream/ad_status.js
window.google_ad_status = 1;

//# fingerprint2.js
// FingerprintJS 2: every visitor is the same one.
(() => {
  const id = "00000000000000000000000000000000";
  const answer = (options, f) => {
    const done = typeof options === "function" ? options : f;
    setTimeout(() => done?.([{ key: "", value: "" }]), 1);
  };
  const Fingerprint2 = function () {};
  Fingerprint2.prototype.get = function (options, f) {
    const done = typeof options === "function" ? options : f;
    setTimeout(() => done?.(id, []), 1);
  };
  Fingerprint2.get = answer;
  Fingerprint2.getPromise = async () => [];
  Fingerprint2.getV18 = (options, f) => new Fingerprint2().get(options, f);
  Fingerprint2.x64hash128 = () => id;
  Fingerprint2.VERSION = "2.1.4";
  window.Fingerprint2 = window.Fingerprint = Fingerprint2;
})();

//# fingerprint3.js
(() => {
  const visitorId = "00000000000000000000";
  const agent = { get: async () => ({ visitorId, components: {}, confidence: { score: 0 }, version: "3" }) };
  window.FingerprintJS = { load: async () => agent, hashComponents: () => visitorId, componentsToDebugString: () => "" };
  window.FingerprintJS.default = window.FingerprintJS;
})();

//# fuckadblock.js-3.2.0 blockadblock.js
// Scripts that look for a blocker: there is none.
(() => {
  const Detector = function () {
    this.options = {};
  };
  Object.assign(Detector.prototype, {
    setOption() { return this; },
    check() {
      for (const f of this.clear ?? []) setTimeout(f, 1);
      return true;
    },
    emitEvent() { return this; },
    clearEvent() { return this; },
    on(found, f) {
      if (!found && typeof f === "function") {
        (this.clear ??= []).push(f);
        setTimeout(f, 1);
      }
      return this;
    },
    onDetected() { return this; },
    onNotDetected(f) { return this.on(false, f); },
  });
  window.FuckAdBlock = window.BlockAdBlock = window.SniffAdBlock = Detector;
  window.fuckAdBlock = window.blockAdBlock = window.sniffAdBlock = new Detector();
})();

//# chartbeat.js
window.pSUPERFLY = { activity: () => {}, virtualPage: () => {} };

//# scorecardresearch.com/beacon.js scorecardresearch_beacon.js
window.COMSCORE = {
  purge: () => (window._comscore = []),
  beacon: () => {},
};

//# outbrain-widget.js widgets.outbrain.com/outbrain.js
(() => {
  const names = ["callClick", "callLoadMore", "callRecs", "callUserZapping", "callWhatIs", "cancelRecommendation",
    "cancelRecs", "closeCard", "closeModal", "closeTbx", "errorInjectionHandler", "getCountOfRecs", "getStat",
    "imageError", "manualVideoClicked", "onOdbReturn", "onVideoClick", "pagerLoad", "recClicked", "refreshSpecificWidget",
    "renderSpaWidgets", "refreshWidget", "reloadWidget", "researchWidget", "returnedError", "returnedHtmlData",
    "returnedIrdData", "returnedJsonData", "scrollLoad", "showDescription", "showRecInIframe", "userZappingMessage", "zappyWidget"];
  const extern = Object.fromEntries(names.map((n) => [n, () => {}]));
  window.OBR = { extern: { ...extern, video: { getVideoRecs: () => {}, videoClicked: () => {} } } };
})();

//# nitropay_ads.js
window.nitroAds = {
  loaded: true,
  siteId: 0,
  version: "",
  addUserToken: () => {},
  clearUserTokens: () => {},
  createAd: async () => ({ onNavigate: () => {}, renderContainers: () => {} }),
  queue: { push: () => {} },
  stop: () => {},
};

//# optimizely.js sensors-analytics.js hd-main.js adthrive_abd.js nobab2.js
(() => {})();
