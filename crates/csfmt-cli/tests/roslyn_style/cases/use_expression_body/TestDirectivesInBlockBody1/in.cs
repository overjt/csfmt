class C
{
    int Bar() { return 0; }
    int Baz() { return 0; }

    int Goo
    {
        get
        {
#if true
            return Bar();
#else
            return Baz();
#endif
        }
    }
}