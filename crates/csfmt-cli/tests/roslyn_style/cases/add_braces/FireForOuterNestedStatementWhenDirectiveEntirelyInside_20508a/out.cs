#define test
class Program
{
    static void Main()
    {
        while (true)
        {
#if test
            if (true)
#endif
                return;
        }
    }
}