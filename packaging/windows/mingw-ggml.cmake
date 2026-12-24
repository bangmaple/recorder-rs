# Read by CMake at every project() of whisper-rs-sys's build (.cargo/config.toml sets CMAKE_PROJECT_INCLUDE).
# ggml drops the "lib" prefix for every WIN32 target, MinGW included, so rustc cannot find libggml*.a and a
# windows-gnu build does not link. Put the prefix back once ggml's targets exist. MSVC is left alone.
if(MINGW AND PROJECT_NAME STREQUAL "ggml")
  function(recorder_prefix_ggml)
    set_target_properties(ggml ggml-base ggml-cpu PROPERTIES PREFIX lib)
  endfunction()
  cmake_language(DEFER CALL recorder_prefix_ggml)
endif()
