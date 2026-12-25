class C
{
    int Goo
    {
        get
        {
            return Bar();
        }

        init
        {
            Bar();
        }
    }

    int Bar() { return 0; }
}