class Program1
{
    static void Main()
    {
        if (true)
        {
            if (true)
            {
                return;
            }
        }

        if (false)
        {
            if (false)
            {
                return;
            }
        }
    }

    void OtherMethod()
    {
        if (true)
        {
            if (true)
            {
                return;
            }
        }
    }
}

class OtherType
{
    void OtherMethod()
    {
        if (true)
        {
            if (true)
            {
                return;
            }
        }
    }
}