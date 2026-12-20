mergeInto(LibraryManager.library, {
  launcher_store_start: function (url_ptr) {
    var state = globalThis.__gizletLauncherStore || (globalThis.__gizletLauncherStore = {});
    var url = UTF8ToString(url_ptr);
    state.json = '';
    state.error = '';
    state.loading = true;
    fetch(url, { headers: { Accept: 'application/json' } })
      .then(function (response) {
        if (!response.ok) throw new Error('Store API ' + response.status);
        return response.text();
      })
      .then(function (body) {
        state.json = body;
        state.loading = false;
      })
      .catch(function (error) {
        state.error = String(error);
        state.loading = false;
      });
  },
  launcher_store_json_len: function () {
    var state = globalThis.__gizletLauncherStore || {};
    return state.json ? lengthBytesUTF8(state.json) + 1 : 0;
  },
  launcher_store_json_copy: function (ptr, capacity) {
    var state = globalThis.__gizletLauncherStore || {};
    if (!state.json) return 0;
    stringToUTF8(state.json, ptr, capacity);
    return 1;
  },
  launcher_store_error_len: function () {
    var state = globalThis.__gizletLauncherStore || {};
    return state.error ? lengthBytesUTF8(state.error) + 1 : 0;
  },
  launcher_store_error_copy: function (ptr, capacity) {
    var state = globalThis.__gizletLauncherStore || {};
    if (!state.error) return 0;
    stringToUTF8(state.error, ptr, capacity);
    return 1;
  }
});
